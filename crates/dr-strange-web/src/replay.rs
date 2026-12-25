//! The replay routes (ROADMAP §19, R3): a model API relayed through `drsg
//! serve`, each call recorded into a runs plane or answered from one.
//!
//! An agent under test changes nothing but its base URL, so everything the
//! relay needs is in the path: `/replay/{plane}/{policy}/{format}/…`, the rest
//! being the provider's own path. The policy is `record` (always ask the
//! model), `replay` (serve a recorded answer, else ask and record), `strict`
//! (serve one, else refuse), `pin:{run}` (serve that run's answers, else
//! refuse) or `pin-prefix:{name}` (the same for every run whose name starts
//! with `name`). `POST /replay/{plane}/run/{name}` names the runs that follow;
//! `POST /replay/{plane}/run` goes back to telling them apart by conversation.
//!
//! The routes forward the caller's own API key, so they answer loopback peers
//! only, and only requests no browser page could have sent: a loopback `Host`
//! (no DNS rebinding) and no `Origin`. Keys are forwarded, never recorded:
//! only bodies reach the plane.
//!
//! A threaded call (Responses `previous_response_id`, Anthropic's `thread`
//! continue) is made whole from the answered calls the relay holds, so it is
//! recorded and looked up as the full conversation. A replayed answer gets an
//! id of the relay's own, and a continue of one is sent on whole.

use std::collections::VecDeque;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ahash::{AHashMap, AHashSet};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path as AxumPath, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use dr_strange_core::Database;
use dr_strange_net::{Destination, Network, NetworkConfig};
use dr_strange_replay::canon::{Block, CallIds, sorted_json};
use dr_strange_replay::config::{Config, ReplayedUsage, UpstreamTimeout};
use dr_strange_replay::fold::{RunsPlane, Source};
use dr_strange_replay::live::{self, Call, Format, Recorder, Served, Wire};
use dr_strange_replay::lookup::{self, Ask, Claim, Lookup, Pin};
use dr_strange_replay::mirror::{Dialect, Mirror};
use dr_strange_replay::noise::Noise;
use dr_strange_replay::rev::Stamper;
use dr_strange_replay::sig::Signatures;
use dr_strange_replay::thread::{self, Threaded, Threads};
use dr_strange_replay::tools::{self, At, ToolAnswer, ToolCall};
use dr_strange_replay::{claude_code, sse, wire};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::server::AppState;

/// The replay settings `serve` runs with.
#[derive(Debug, Clone, Default)]
pub struct ReplayOptions {
    /// The `[replay]` section.
    pub config: Config,
    /// `[network]`: the proxy calls to a provider take, the environment winning.
    pub network: NetworkConfig,
    /// The source tree this server was given: the only one git is run in to
    /// stamp a run.
    pub source_root: Option<PathBuf>,
}

/// What the replay routes share: their options and the run each plane is told.
pub(crate) struct Relay {
    pub(crate) options: ReplayOptions,
    network: Network,
    declared: Mutex<AHashMap<String, String>>,
    mirrors: Mutex<AHashMap<(String, Dialect), Mirror>>,
    threads: Mutex<Threads>,
    channels: Mutex<AHashMap<String, Channels>>,
    /// Told whenever a tool call is claimed, for answers held back until then.
    claimed: Condvar,
    /// Per plane, held from a `pin-prefix:` lookup until its answer is bound,
    /// so two channels never take one run.
    pinning: Mutex<AHashMap<String, Arc<Mutex<()>>>>,
}

/// The answers recently given on one plane, each an agent's channel.
#[derive(Debug, Default)]
struct Channels {
    /// The latest answers, oldest first.
    open: VecDeque<Open>,
    /// The number the next answer is given.
    next: u64,
    /// Whether a tool server's traffic reached the plane through the relay.
    tooled: bool,
    /// The recorded run each raw call id was served from, under `pin-prefix:`.
    bound: AHashMap<String, String>,
    /// Raw call ids answers from more than one run issued, which tell no channel apart.
    clashed: AHashSet<String>,
    /// The recorded runs some channel was served from.
    taken: AHashSet<String>,
    /// The run each MCP session's calls were claimed for.
    sessions: AHashMap<String, String>,
    /// Live tool results kept under the answer their call was claimed for,
    /// until the agent's next call says whose they were.
    filed: VecDeque<Filed>,
    /// Results served for a call that more than one agent had open.
    guessed: VecDeque<Kept>,
}

/// A tool call and the result it got.
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    /// The server's name.
    pub(crate) server: String,
    /// The tool.
    pub(crate) tool: String,
    /// Its arguments.
    pub(crate) args: Value,
    /// The `tools/call` result.
    pub(crate) result: Value,
}

impl Kept {
    fn call(&self) -> ToolCall<'_> {
        ToolCall {
            server: &self.server,
            tool: &self.tool,
            args: &self.args,
        }
    }
}

/// A live tool result, and where it was kept.
#[derive(Debug, Clone)]
pub(crate) struct Filed {
    /// The call and its result.
    pub(crate) kept: Kept,
    /// The answer it was kept under.
    pub(crate) answer: String,
    /// The run it was kept under.
    pub(crate) run: String,
    /// When it was answered.
    pub(crate) when: String,
}

/// The answer a tool call was claimed for.
#[derive(Debug, Clone)]
pub(crate) struct Claimed {
    /// The answer.
    pub(crate) last: LastAnswer,
    /// Whether another agent had the same call open, and nothing told them apart.
    pub(crate) guessed: bool,
}

/// An answer an agent got, and the tool calls it still has open.
#[derive(Debug)]
struct Open {
    /// Its number on the plane, in the order the answers were given.
    seq: u64,
    /// When it was given.
    at: Instant,
    /// The answer.
    last: LastAnswer,
    /// Its tool calls not yet made, as tool and sorted input.
    calls: Vec<(String, String)>,
    /// Whether the agent has it: a replayed answer is not until its hold ends.
    sent: bool,
}

/// How long a replayed answer waits for an older one's identical tool call to be made first.
const HOLD: Duration = Duration::from_secs(3);

/// How many answers a plane keeps open for tool calls to find.
const OPEN_ANSWERS: usize = 256;

/// The answer a plane's agent last got, which the tool calls it makes next
/// answer.
#[derive(Debug, Clone)]
pub(crate) struct LastAnswer {
    /// The answer's node key.
    pub(crate) answer: String,
    /// The key of the run it was recorded into.
    pub(crate) run: String,
    /// That run's name.
    pub(crate) name: String,
    /// The run a replayed answer came from, or the one pinned.
    pub(crate) source: Option<String>,
    /// The policy it was asked under.
    pub(crate) policy: Policy,
}

impl Relay {
    /// What stamps a run recorded into `plane`.
    pub(crate) fn stamper(&self, db: &Database, plane: &RunsPlane) -> Stamper {
        Stamper::of(db, plane, self.options.source_root.as_deref())
    }

    /// Checks the options can be used at all, so a bad rule fails `serve` at start.
    pub(crate) fn new(options: ReplayOptions) -> anyhow::Result<Self> {
        noise(&options.config)?;
        Ok(Self {
            network: Network::resolve(&options.network)?,
            options,
            declared: Mutex::new(AHashMap::new()),
            mirrors: Mutex::new(AHashMap::new()),
            threads: Mutex::new(Threads::default()),
            channels: Mutex::new(AHashMap::new()),
            claimed: Condvar::new(),
            pinning: Mutex::new(AHashMap::new()),
        })
    }

    /// The OTLP routes' mirrors, one per plane named and agent.
    pub(crate) fn mirrors(&self) -> MutexGuard<'_, AHashMap<(String, Dialect), Mirror>> {
        self.mirrors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The answered calls a threaded call may continue.
    fn threads(&self) -> MutexGuard<'_, Threads> {
        self.threads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How calls to a provider or a tool server are routed.
    pub(crate) fn network(&self) -> &Network {
        &self.network
    }

    fn channels(&self) -> MutexGuard<'_, AHashMap<String, Channels>> {
        self.channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The answer `plane`'s agents last got.
    pub(crate) fn last(&self, plane: &str) -> Option<LastAnswer> {
        self.channels()
            .get(plane)
            .and_then(|c| c.open.iter().rev().find(|o| o.sent))
            .map(|o| o.last.clone())
    }

    /// The answer on `plane` that `call` from MCP `session` belongs to, that
    /// call closed: the latest with it open on the session's run, else on a
    /// run no other session holds, else on any. It was guessed when another
    /// run had the call open from an answer given moments apart.
    pub(crate) fn claim(
        &self,
        plane: &str,
        call: ToolCall<'_>,
        session: Option<&str>,
    ) -> Option<Claimed> {
        let empty = json!({});
        let input = sorted_json(if call.args.is_null() {
            &empty
        } else {
            call.args
        });
        let asks = |(t, a): &(String, String)| *a == input && tools::names_tool(t, call);
        let mut channels = self.channels();
        let c = channels.get_mut(plane)?;
        let open: Vec<usize> = (0..c.open.len())
            .filter(|&i| c.open[i].sent && c.open[i].calls.iter().any(asks))
            .collect();
        let run = |i: usize| c.open[i].last.run.as_str();
        let own = session.and_then(|s| c.sessions.get(s)).map(String::as_str);
        let held = |r: &str| {
            c.sessions
                .iter()
                .any(|(s, held)| Some(s.as_str()) != session && held == r)
        };
        let apart = |i: usize, j: usize| {
            let (a, b) = (c.open[i].at, c.open[j].at);
            a.max(b).duration_since(a.min(b))
        };
        let (pick, guessed) = match open.iter().copied().rfind(|&i| Some(run(i)) == own) {
            Some(i) => (i, false),
            None => {
                let free: Vec<usize> = open.iter().copied().filter(|&i| !held(run(i))).collect();
                let pool = if free.is_empty() { &open } else { &free };
                let latest = *pool.last()?;
                let rival = |&i: &usize| run(i) != run(latest) && apart(i, latest) < HOLD;
                (latest, pool.iter().any(rival))
            }
        };
        let last = c.open[pick].last.clone();
        let calls = &mut c.open[pick].calls;
        if let Some(i) = calls.iter().position(asks) {
            calls.remove(i);
        }
        if let Some(s) = session {
            c.sessions.insert(s.to_string(), last.run.clone());
        }
        drop(channels);
        self.claimed.notify_all();
        Some(Claimed { last, guessed })
    }

    /// The lock a `pin-prefix:` call on `plane` holds from its lookup until its answer is bound.
    fn pinning(&self, plane: &str) -> Arc<Mutex<()>> {
        self.pinning
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(plane.to_string())
            .or_default()
            .clone()
    }

    /// Notes that a tool server's traffic reaches `plane` through the relay,
    /// so its replayed answers may be held back for a tool call.
    pub(crate) fn tooled(&self, plane: &str) {
        self.channels().entry(plane.to_string()).or_default().tooled = true;
    }

    /// Remembers a live tool result kept under the answer its call was claimed for.
    pub(crate) fn file(&self, plane: &str, filed: Filed) {
        let mut channels = self.channels();
        let kept = &mut channels.entry(plane.to_string()).or_default().filed;
        kept.push_back(filed);
        while kept.len() > OPEN_ANSWERS {
            kept.pop_front();
        }
    }

    /// Remembers a result served for a call more than one agent had open.
    pub(crate) fn guess(&self, plane: &str, kept: Kept) {
        let mut channels = self.channels();
        let guessed = &mut channels.entry(plane.to_string()).or_default().guessed;
        guessed.push_back(kept);
        while guessed.len() > OPEN_ANSWERS {
            guessed.pop_front();
        }
    }

    /// The live results `request` hands back that were kept elsewhere than
    /// under `run`'s last answer, taken off the list, each with that answer.
    fn misfiled(&self, plane: &str, run: &str, request: &wire::Request) -> Vec<(Filed, String)> {
        let returned = tools::returned(request);
        if returned.is_empty() {
            return Vec::new();
        }
        let mut channels = self.channels();
        let Some(c) = channels.get_mut(plane) else {
            return Vec::new();
        };
        let Some(asked) = c.open.iter().rev().find(|o| o.last.run == run) else {
            return Vec::new();
        };
        let answer = asked.last.answer.clone();
        let mut out = Vec::new();
        for r in &returned {
            let Some(i) = c
                .filed
                .iter()
                .position(|f| r.is(f.kept.call(), &f.kept.result))
            else {
                continue;
            };
            let Some(f) = c.filed.remove(i) else {
                continue;
            };
            if f.answer != answer || f.run != run {
                out.push((f, answer.clone()));
            }
        }
        out
    }

    /// A note for a refused call that hands back a result served for a call
    /// more than one agent had open.
    fn crossed(&self, plane: &str, request: &wire::Request) -> Option<String> {
        let returned = tools::returned(request);
        let channels = self.channels();
        let c = channels.get(plane)?;
        let hit = c
            .guessed
            .iter()
            .find(|g| returned.iter().any(|r| r.answers(g.call())))?;
        Some(format!(
            "this conversation hands back a result served for `{}` {} on `{}`, a call more than one agent made at once; \
             nothing in an MCP call says which agent made it, so that result may be another agent's\n",
            hit.tool,
            sorted_json(&hit.args),
            hit.server
        ))
    }

    /// Opens `last` with its tool `calls`, `sent` once the agent has it,
    /// closing its run's earlier answers and those of the run it was replayed
    /// from; returns its number on the plane.
    fn remember(
        &self,
        plane: &str,
        last: LastAnswer,
        calls: Vec<(String, String)>,
        sent: bool,
    ) -> u64 {
        let mut channels = self.channels();
        let c = channels.entry(plane.to_string()).or_default();
        // A run that asks the model again, or is being replayed, will make no more of its earlier calls.
        let done = |o: &Open| o.last.run == last.run || last.source.as_ref() == Some(&o.last.name);
        for o in c.open.iter_mut().filter(|o| done(o)) {
            o.calls.clear();
        }
        let seq = c.next;
        c.next += 1;
        c.open.push_back(Open {
            seq,
            at: Instant::now(),
            last,
            calls,
            sent,
        });
        while c.open.len() > OPEN_ANSWERS {
            c.open.pop_front();
        }
        seq
    }

    /// Holds back the replayed answer numbered `seq`, asked for at `asked`,
    /// while an answer given to another replayed run since then still has one
    /// of its tool calls open, so that agent's identical call is made, and
    /// told apart, first; then marks it sent.
    fn hold(&self, plane: &str, seq: u64, asked: Instant) {
        let waiting = |channels: &mut AHashMap<String, Channels>| {
            let Some(c) = channels.get(plane).filter(|c| c.tooled) else {
                return false;
            };
            let Some(mine) = c.open.iter().find(|o| o.seq == seq) else {
                return false;
            };
            c.open.iter().take_while(|o| o.seq < seq).any(|o| {
                o.last.run != mine.last.run
                    && o.last.policy != Policy::Record
                    && o.at >= asked
                    && o.calls.iter().any(|call| mine.calls.contains(call))
            })
        };
        let started = Instant::now();
        let guard = self.channels();
        let (guard, timed_out) = self
            .claimed
            .wait_timeout_while(guard, HOLD, waiting)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut channels = guard;
        if let Some(o) = channels
            .get_mut(plane)
            .and_then(|c| c.open.iter_mut().find(|o| o.seq == seq))
        {
            o.sent = true;
        }
        drop(channels);
        let held = started.elapsed();
        if held >= Duration::from_millis(1) {
            tracing::debug!(
                plane,
                held_ms = held.as_millis(),
                "a replayed answer was held back"
            );
        }
        if timed_out.timed_out() {
            tracing::warn!(
                plane,
                "a replayed answer was held back the whole time; another agent's identical tool call never came"
            );
        }
    }

    /// Binds the raw call ids an answer served from `run` issued to that run.
    fn bind(&self, plane: &str, ids: &[String], run: &str) {
        let mut channels = self.channels();
        let c = channels.entry(plane.to_string()).or_default();
        for id in ids {
            if c.clashed.contains(id) {
                continue;
            }
            match c.bound.get(id) {
                Some(other) if other != run => {
                    c.bound.remove(id);
                    c.clashed.insert(id.clone());
                }
                _ => {
                    c.bound.insert(id.clone(), run.to_string());
                }
            }
        }
        c.taken.insert(run.to_string());
    }

    /// The recorded run a call carrying `ids` is bound to, none when they name
    /// two, and the runs other channels hold.
    fn binding<'a>(
        &self,
        plane: &str,
        ids: impl Iterator<Item = &'a str>,
    ) -> (Option<String>, Vec<String>) {
        let channels = self.channels();
        let Some(c) = channels.get(plane) else {
            return (None, Vec::new());
        };
        let runs: AHashSet<&String> = ids.filter_map(|id| c.bound.get(id)).collect();
        let own = match runs.len() {
            1 => runs.into_iter().next().cloned(),
            _ => None,
        };
        let avoid = c
            .taken
            .iter()
            .filter(|r| Some(*r) != own.as_ref())
            .cloned()
            .collect();
        (own, avoid)
    }

    /// Forgets which recorded runs `plane`'s channels and sessions were bound to.
    fn unbind(&self, plane: &str) {
        if let Some(c) = self.channels().get_mut(plane) {
            c.bound.clear();
            c.clashed.clear();
            c.taken.clear();
            c.sessions.clear();
            c.guessed.clear();
        }
    }

    pub(crate) fn declared(&self, plane: &str) -> Option<String> {
        self.declared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(plane)
            .cloned()
    }
}

/// The largest answer relayed.
const MAX_ANSWER: u64 = 64 * 1024 * 1024;
/// Chunks of a live stream held between the provider and a slow caller.
const STREAM_BUFFER: usize = 64;
/// Request headers a provider needs; nothing else is forwarded.
const FORWARDED: &[&str] = &[
    "authorization",
    "x-api-key",
    "anthropic-version",
    "anthropic-beta",
    "openai-organization",
    "openai-project",
    "x-goog-api-key",
    "x-goog-api-client",
    "content-type",
    "accept",
    "user-agent",
];
/// Response headers a client may act on; nothing else is relayed back.
const RETURNED: &[&str] = &["content-type", "request-id", "x-request-id", "retry-after"];

/// How long the tool route may take to answer one op.
const TOOL_OP_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends one op to the tool route of the drsg at `base`, which must be on
/// this machine: the route answers loopback only, and nothing is proxied.
pub fn tool_op(base: &str, plane: &str, server: &str, op: &Value) -> Result<Value, String> {
    let url = format!(
        "{}/replay/{plane}/tool/{server}",
        base.trim_end_matches('/')
    );
    let parsed = url::Url::parse(&url).map_err(|e| format!("{url} is not a url: {e}"))?;
    if !parsed.host_str().is_some_and(is_loopback_host) {
        return Err(format!(
            "{base} is not on this machine; the tool route answers loopback only"
        ));
    }
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(TOOL_OP_TIMEOUT))
        .http_status_as_error(false)
        .build();
    let mut reply = ureq::Agent::new_with_config(config)
        .post(parsed.as_str())
        .send_json(op)
        .map_err(|e| format!("{url}: {e}"))?;
    let status = reply.status();
    let text = reply
        .body_mut()
        .with_config()
        .limit(MAX_ANSWER)
        .read_to_string()
        .map_err(|e| format!("reading what {url} answered: {e}"))?;
    if !status.is_success() {
        return Err(format!("{url} answered HTTP {status}: {text}"));
    }
    serde_json::from_str(&text)
        .map_err(|_| format!("{url} answered {} bytes that are not json", text.len()))
}

/// The replay routes.
pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/replay/{plane}/run", post(clear))
        .route("/replay/{plane}/run/", post(clear))
        .route("/replay/{plane}/run/{name}", post(declare))
        .route("/replay/{plane}/{policy}/{format}/{*rest}", any(relay))
        .merge(crate::mirror::router())
        .merge(crate::pi::router())
        .merge(crate::tools::router())
        .merge(crate::mcp_proxy::router())
}

/// How a call is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Policy {
    Record,
    Replay,
    Strict,
    Pin(String),
    PinPrefix(String),
}

impl Policy {
    fn parse(text: &str) -> Option<Self> {
        let named = |prefix: &str| {
            text.strip_prefix(prefix)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        };
        match text {
            "record" => Some(Policy::Record),
            "replay" => Some(Policy::Replay),
            "strict" => Some(Policy::Strict),
            _ => named("pin:")
                .map(Policy::Pin)
                .or_else(|| named("pin-prefix:").map(Policy::PinPrefix)),
        }
    }

    /// Whether a call with nothing recorded is refused rather than asked live.
    pub(crate) fn refuses_misses(&self) -> bool {
        *self == Policy::Strict || self.pin().is_some()
    }

    /// The recorded runs this policy serves from, when it pins any.
    pub(crate) fn pin(&self) -> Option<Pin<'_>> {
        match self {
            Policy::Pin(run) => Some(Pin::Run(run)),
            Policy::PinPrefix(prefix) => Some(Pin::Prefix(prefix)),
            _ => None,
        }
    }
}

async fn declare(
    State(state): State<Arc<AppState>>,
    AxumPath((plane, name)): AxumPath<(String, String)>,
    request: Request,
) -> Response {
    if let Err(why) = guard(&request) {
        return refuse(why);
    }
    let mut declared = state
        .relay
        .declared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    declared.insert(plane.clone(), name.clone());
    drop(declared);
    state.relay.unbind(&plane);
    axum::Json(json!({"plane": plane, "run": name})).into_response()
}

async fn clear(
    State(state): State<Arc<AppState>>,
    AxumPath(plane): AxumPath<String>,
    request: Request,
) -> Response {
    if let Err(why) = guard(&request) {
        return refuse(why);
    }
    state
        .relay
        .declared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&plane);
    state.relay.unbind(&plane);
    axum::Json(json!({"plane": plane, "run": null})).into_response()
}

/// Refuses a peer off loopback, a request a proxy forwarded, a non-loopback
/// `Host`, and any browser page.
pub(crate) fn guard(request: &Request) -> Result<(), &'static str> {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    if !peer.is_some_and(|ip| ip.is_loopback()) {
        return Err("the replay routes answer this machine only");
    }
    if crate::assets::is_forwarded(request.headers()) {
        return Err("the replay routes do not answer through a proxy");
    }
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default();
    if !is_loopback_host(host) {
        return Err("the replay routes answer a loopback Host only");
    }
    if request.headers().contains_key(header::ORIGIN) {
        return Err("the replay routes do not answer a browser page");
    }
    Ok(())
}

pub(crate) fn refuse(why: &str) -> Response {
    (StatusCode::FORBIDDEN, why.to_string()).into_response()
}

/// Whether a `Host` value names this machine: `localhost` or a loopback address.
fn is_loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost")
        || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// A call to relay, as the route received it.
struct Incoming {
    plane: String,
    policy: Policy,
    format: Format,
    rest: String,
    query: Option<String>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
}

/// What goes back to the caller.
struct Outgoing {
    status: StatusCode,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: Vec<u8>,
}

impl IntoResponse for Outgoing {
    fn into_response(self) -> Response {
        let mut response = Response::new(Body::from(self.body));
        *response.status_mut() = self.status;
        for (name, value) in self.headers {
            response.headers_mut().append(name, value);
        }
        response
    }
}

async fn relay(
    State(state): State<Arc<AppState>>,
    AxumPath((plane, policy, format, rest)): AxumPath<(String, String, String, String)>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Response {
    if let Err(why) = guard(&request) {
        return refuse(why);
    }
    let Some(policy) = Policy::parse(&policy) else {
        return (
            StatusCode::NOT_FOUND,
            format!("`{policy}` is not a replay policy: record, replay, strict, pin:<run> or pin-prefix:<name>"),
        )
            .into_response();
    };
    let Some(format) = Format::parse(&format) else {
        return (
            StatusCode::NOT_FOUND,
            format!("`{format}` is not a format: anthropic, openai, responses or gemini"),
        )
            .into_response();
    };
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, crate::server::MAX_BODY).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "the request body is too large",
        )
            .into_response();
    };
    let incoming = Incoming {
        plane,
        policy,
        format,
        rest,
        query,
        method: parts.method,
        headers: parts.headers,
        body,
    };
    match tokio::task::spawn_blocking(move || answer(&state, incoming)).await {
        Ok(out) => out.into_response(),
        Err(e) => {
            tracing::error!(error = %e, "replay relay task failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "relay task failed").into_response()
        }
    }
}

/// What a call is answered with: one body, or a stream still arriving.
enum Reply {
    Whole(Outgoing),
    Stream {
        head: Outgoing,
        chunks: mpsc::Receiver<std::io::Result<Bytes>>,
    },
}

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        match self {
            Reply::Whole(out) => out.into_response(),
            Reply::Stream { mut head, chunks } => {
                head.body.clear();
                let mut response = head.into_response();
                *response.body_mut() = Body::from_stream(ReceiverStream::new(chunks));
                response
            }
        }
    }
}

/// Answers one call: from the plane, from the model, or with a refusal.
fn answer(state: &Arc<AppState>, mut incoming: Incoming) -> Reply {
    let asked = Instant::now();
    let relay = &state.relay;
    let Some(model) = recordable(&incoming) else {
        return Reply::Whole(forward(relay, &incoming).unwrap_or_else(|e| e));
    };
    let Ok(mut body) = serde_json::from_slice::<Value>(&incoming.body) else {
        let bad = error(
            incoming.format,
            StatusCode::BAD_REQUEST,
            "the request body is not JSON",
        );
        return Reply::Whole(bad);
    };
    let whole = match made_whole(relay, &mut incoming, &mut body) {
        Ok(whole) => whole,
        Err(refusal) => return Reply::Whole(refusal),
    };
    let call = &incoming;
    let noise = match noise(&relay.options.config) {
        Ok(n) => n,
        Err(e) => {
            return Reply::Whole(error(
                call.format,
                StatusCode::INTERNAL_SERVER_ERROR,
                &e.to_string(),
            ));
        }
    };
    let mut ids = CallIds::default();
    let mut request = match call.format.request(&body, &mut ids, &noise) {
        Ok(r) => r,
        Err(e) => return Reply::Whole(error(call.format, StatusCode::BAD_REQUEST, &e.to_string())),
    };
    if request.model.is_none() {
        request.model = model;
    }
    let (db, plane) = runs_plane(state, &call.plane);
    let streamed = streams(call, &body);
    let mut recorded = Recorded {
        db,
        plane,
        request,
        ids,
        noise,
        format: call.format,
        route: call.plane.clone(),
        served: Served::Live,
        whole,
        policy: call.policy.clone(),
        source: None,
    };
    let pinning = matches!(call.policy, Policy::PinPrefix(_)).then(|| relay.pinning(&call.plane));
    let bound = pinning.as_deref().map(|lock| {
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    if call.policy != Policy::Record {
        match replayed(relay, &relay.options.config.matched.0, &recorded, call) {
            Ok(Some(hit)) => {
                recorded.served = Served::Replay;
                recorded.source = Some(hit.run.clone());
                let (out, seq) = served(state, &recorded, call, hit, streamed);
                drop(bound);
                if let Some(seq) = seq {
                    relay.hold(&call.plane, seq, asked);
                }
                return Reply::Whole(out);
            }
            Ok(None) => {}
            Err(refusal) => return Reply::Whole(refusal),
        }
    }
    if streamed.is_some() {
        return match stream(state, call, recorded) {
            Ok(reply) => reply,
            Err(failed) => Reply::Whole(failed),
        };
    }
    let mut out = match forward(relay, call) {
        Ok(out) => out,
        Err(failed) => return Reply::Whole(failed),
    };
    if out.status.is_success() {
        let run = record(state, &recorded, &out.body).map(|(run, _)| run);
        if let Ok(answer) = serde_json::from_slice::<Value>(&out.body) {
            let id = call.format.response_id(&answer).unwrap_or_default();
            keep(relay, &recorded, &id, &answer, false);
        }
        out.headers.extend(told(run.as_deref(), Served::Live));
    }
    Reply::Whole(out)
}

/// The whole call a threaded call stands for, made the body that is read,
/// and the body sent on when a provider could not resolve it; `None` for a
/// format with no threads.
fn made_whole(
    relay: &Relay,
    incoming: &mut Incoming,
    body: &mut Value,
) -> Result<Option<Value>, Outgoing> {
    if !thread::threaded(incoming.format) {
        return Ok(None);
    }
    let resolved = relay.threads().resolve(incoming.format, body);
    match resolved {
        Threaded::Whole => {}
        Threaded::Continued { whole, forward } => {
            if let Some(alone) = forward {
                incoming.body = Bytes::from(alone.to_string());
            }
            *body = whole;
        }
        Threaded::Unknown(id) => return Err(unheld(relay, incoming, &id)),
    }
    Ok(Some(body.clone()))
}

/// A recorded answer served: recorded as a run of its own, under an id of
/// the relay's own when its format is threaded, whole or as a stream, its
/// usage zeroed when `[replay] replayed_usage` says so; with the answer's
/// number on the plane, when it was recorded.
fn served(
    state: &Arc<AppState>,
    recorded: &Recorded,
    call: &Incoming,
    hit: lookup::Hit,
    streamed: Option<bool>,
) -> (Outgoing, Option<u64>) {
    let raw = hit.raw;
    let relay = &state.relay;
    let folded = record(state, recorded, raw.as_bytes());
    let mut headers = told(folded.as_ref().map(|(run, _)| run.as_str()), Served::Replay);
    if let Some(from) = recorded
        .source
        .as_deref()
        .and_then(|r| HeaderValue::from_str(r).ok())
    {
        headers.push((HeaderName::from_static("x-drsg-replayed-from"), from));
    }
    if let Some(model) = hit.model.and_then(|m| HeaderValue::from_str(&m).ok()) {
        headers.push((HeaderName::from_static("x-drsg-model"), model));
    }
    if let Some(params) = hit.params.and_then(|p| HeaderValue::from_str(&p).ok()) {
        headers.push((HeaderName::from_static("x-drsg-params"), params));
    }
    let zero = relay.options.config.replayed_usage == ReplayedUsage::Zero;
    let answer = serde_json::from_str::<Value>(&raw).map(|mut answer| {
        if zero {
            call.format.zero_usage(&mut answer);
        }
        if recorded.whole.is_some() {
            let id = relay.threads().issue(call.format);
            answer["id"] = Value::String(id.clone());
            keep(relay, recorded, &id, &answer, true);
        }
        answer
    });
    let body = match (streamed, answer) {
        (Some(sse), Ok(answer)) => {
            headers.push(content_type(call.format, Some(sse)));
            sse::playback(call.format, &answer, sse).into_bytes()
        }
        (None, Ok(answer)) if recorded.whole.is_some() || zero => {
            headers.push(content_type(call.format, None));
            answer.to_string().into_bytes()
        }
        _ => {
            headers.push(content_type(call.format, None));
            raw.into_bytes()
        }
    };
    let seq = folded.map(|(_, seq)| seq);
    let out = Outgoing {
        status: StatusCode::OK,
        headers,
        body,
    };
    (out, seq)
}

/// A continue of an answer the relay does not hold: a strict or pinned
/// replay refuses it; otherwise it is sent on as it came and not recorded,
/// since the conversation it belongs to is not known.
fn unheld(relay: &Relay, call: &Incoming, id: &str) -> Outgoing {
    if call.policy.refuses_misses() {
        let why = format!(
            "this call continues `{id}`, an answer this server does not hold; \
             start the conversation through this route to replay it"
        );
        return error(call.format, StatusCode::UNPROCESSABLE_ENTITY, &why);
    }
    tracing::warn!(plane = %call.plane, previous = %id, "a continue of an unheld answer was relayed unrecorded");
    forward(relay, call).unwrap_or_else(|e| e)
}

/// Holds an answered threaded call for a continue to name.
fn keep(relay: &Relay, r: &Recorded, id: &str, answer: &Value, issued: bool) {
    if let Some(whole) = &r.whole {
        relay
            .threads()
            .hold(id, whole.clone(), answer.clone(), issued);
    }
}

/// The recorded answer to serve, `None` to ask the model, or a refusal;
/// `matched` names the parameters it must have been recorded under.
fn replayed(
    relay: &Relay,
    matched: &[String],
    r: &Recorded,
    call: &Incoming,
) -> Result<Option<lookup::Hit>, Outgoing> {
    let (own, avoid) = match call.policy {
        Policy::PinPrefix(_) => relay.binding(&r.route, r.ids.raw()),
        _ => (None, Vec::new()),
    };
    let ask = Ask {
        plane: &r.plane,
        format: call.format,
        pin: call.policy.pin(),
        model: r.request.model.as_deref(),
        params: matched,
        claim: Claim {
            prefer: own.as_deref(),
            avoid: &avoid,
        },
    };
    match lookup::lookup(&r.db, &ask, &r.request) {
        Ok(Lookup::Hit(hit)) => Ok(Some(hit)),
        Ok(Lookup::Miss(miss)) if call.policy.refuses_misses() => {
            let mut why = miss.render();
            why.extend(relay.crossed(&r.route, &r.request));
            Err(error(call.format, StatusCode::UNPROCESSABLE_ENTITY, &why))
        }
        Ok(Lookup::Miss(_)) => Ok(None),
        Err(e) => Err(error(
            call.format,
            StatusCode::INTERNAL_SERVER_ERROR,
            &e.to_string(),
        )),
    }
}

/// Relays a live stream to the caller as it arrives, keeping a copy, and
/// records what it adds up to once it ends. A stream the caller abandons, or
/// one that ends in an error, is not recorded.
fn stream(state: &Arc<AppState>, call: &Incoming, recorded: Recorded) -> Result<Reply, Outgoing> {
    let mut response = send(&state.relay, call)?;
    let mut head = head(&response);
    if !head.status.is_success() {
        head.body = read_whole(&state.relay, call, &mut response)?;
        return Ok(Reply::Whole(head));
    }
    head.headers.extend(told(None, Served::Live));
    let (tx, rx) = mpsc::channel(STREAM_BUFFER);
    let limit = state.relay.options.config.upstream_timeout(call.format);
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        let mut reader = response.body_mut().as_reader();
        let mut kept = Vec::new();
        let mut chunk = vec![0; 16 * 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    kept.extend_from_slice(&chunk[..n]);
                    if tx
                        .blocking_send(Ok(Bytes::copy_from_slice(&chunk[..n])))
                        .is_err()
                    {
                        return;
                    }
                }
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::TimedOut {
                        tracing::warn!(plane = %recorded.route, limit = %limit.setting, "a relayed stream ran out of time");
                    }
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
            }
        }
        drop(tx);
        match sse::assemble(recorded.format, &kept) {
            Ok(whole) => {
                record(&state, &recorded, whole.to_string().as_bytes());
                let id = recorded.format.response_id(&whole).unwrap_or_default();
                keep(&state.relay, &recorded, &id, &whole, false);
            }
            Err(e) => {
                tracing::warn!(plane = %recorded.route, error = %e, "a relayed stream was not recorded");
            }
        }
    });
    Ok(Reply::Stream { head, chunks: rx })
}

/// One call's answer to fold, and everything needed to fold it.
struct Recorded {
    db: Arc<Database>,
    plane: RunsPlane,
    request: wire::Request,
    ids: CallIds,
    noise: Noise,
    format: Format,
    route: String,
    served: Served,
    /// The whole call, for a threaded format: what a continue builds on.
    whole: Option<Value>,
    /// The policy the call was asked under.
    policy: Policy,
    /// The run a replayed answer came from.
    source: Option<String>,
}

/// Folds an answer into its run, remembering it as the plane's last: the
/// run's name and the answer's number on the plane. A failure is logged,
/// never the caller's.
fn record(state: &AppState, r: &Recorded, raw: &[u8]) -> Option<(String, u64)> {
    let mut ids = r.ids.clone();
    let folded = (|| -> anyhow::Result<(String, u64)> {
        let body: Value = serde_json::from_slice(raw)?;
        let asked: Vec<String> = r.ids.raw().map(str::to_string).collect();
        let response = r.format.response(&body, &mut ids, &r.noise)?;
        let answered: Vec<String> = ids
            .raw()
            .filter(|id| !asked.iter().any(|a| a == id))
            .map(str::to_string)
            .collect();
        let calls: Vec<(String, String)> = response
            .message
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::ToolUse { name, input, .. } => Some((name.clone(), input.clone())),
                _ => None,
            })
            .collect();
        let raw = String::from_utf8_lossy(raw);
        let signatures = Signatures::new(state.relay.options.config.signature.clone());
        let declared = state.relay.declared(&r.route);
        let rules = r.noise.fingerprint();
        let stamp = state.relay.stamper(&r.db, &r.plane);
        let recorder = Recorder {
            plane: &r.plane,
            source: Source::PROXY,
            declared: declared.as_deref(),
            signatures: &signatures,
            rules: rules.as_deref(),
            stamp: &stamp,
        };
        let at = dr_strange_core::time::epoch_ms_to_rfc3339(now_ms());
        let request_id = r.format.response_id(&body).unwrap_or_default();
        let done = live::append(
            &r.db,
            &recorder,
            &Call {
                format: r.format,
                request: &r.request,
                response: &response,
                raw: Some(&raw),
                request_id: &request_id,
                at: &at,
                served: r.served,
                replayed_from: r.source.as_deref(),
                wire: Wire {
                    asked: &asked,
                    answered: &answered,
                },
            },
        )?;
        if let (Policy::PinPrefix(_), Some(from)) = (&r.policy, &r.source) {
            state.relay.bind(&r.route, &answered, from);
        }
        for (f, answer) in state.relay.misfiled(&r.route, &done.key, &r.request) {
            let from = At {
                answer: &f.answer,
                run: Some(&f.run),
                pin: None,
            };
            let to = At {
                answer: &answer,
                run: Some(&done.key),
                pin: None,
            };
            let answered = ToolAnswer {
                result: &f.kept.result,
                when: &f.when,
            };
            if let Err(e) = tools::refile(&r.db, &r.plane, from, to, f.kept.call(), answered) {
                tracing::warn!(plane = %r.route, error = %e, "a tool result was not moved to its agent's run");
            }
        }
        let pinned = match &r.policy {
            Policy::Pin(run) => Some(run.clone()),
            _ => None,
        };
        let seq = state.relay.remember(
            &r.route,
            LastAnswer {
                answer: done.answer,
                run: done.key,
                name: done.run.clone(),
                source: pinned.or_else(|| r.source.clone()),
                policy: r.policy.clone(),
            },
            calls,
            r.served != Served::Replay,
        );
        Ok((done.run, seq))
    })();
    match folded {
        Ok(run) => Some(run),
        Err(e) => {
            tracing::warn!(plane = %r.route, error = %e, "a relayed call was not recorded");
            None
        }
    }
}

/// The `content-type` of an answer: JSON, or a stream (`Some(sse)`), which
/// for Gemini without `alt=sse` is a JSON array.
fn content_type(format: Format, stream: Option<bool>) -> (HeaderName, HeaderValue) {
    let value = match (format, stream) {
        (Format::Gemini, Some(false)) | (_, None) => "application/json",
        _ => "text/event-stream",
    };
    (header::CONTENT_TYPE, HeaderValue::from_static(value))
}

/// The headers saying where an answer came from and which run it joined.
fn told(run: Option<&str>, served: Served) -> Vec<(HeaderName, HeaderValue)> {
    let mut out = vec![(
        HeaderName::from_static("x-drsg-served"),
        HeaderValue::from_static(served.as_str()),
    )];
    if let Some(value) = run.and_then(|r| HeaderValue::from_str(r).ok()) {
        out.push((HeaderName::from_static("x-drsg-run"), value));
    }
    out
}

/// The model a recordable call names in its path, or `None` when the call is
/// not one a format reads (`count_tokens`, a model list, …). A Gemini call
/// names its model only here; the others name it in the body.
fn recordable(call: &Incoming) -> Option<Option<String>> {
    if call.method != Method::POST {
        return None;
    }
    let rest = call.rest.trim_end_matches('/');
    match call.format {
        Format::Anthropic => (rest == "v1/messages").then_some(None),
        Format::OpenAi => rest.ends_with("chat/completions").then_some(None),
        Format::Responses => rest.ends_with("responses").then_some(None),
        Format::Gemini => {
            let (_, model) = rest.split_once("models/")?;
            let (model, verb) = model.split_once(':')?;
            matches!(verb, "generateContent" | "streamGenerateContent")
                .then(|| Some(model.to_string()))
        }
    }
}

/// Whether the call asks for a stream: `None` for one body, `Some(sse)` for a
/// stream, `sse` false only for Gemini's plain JSON-array stream.
fn streams(call: &Incoming, body: &Value) -> Option<bool> {
    match call.format {
        Format::Gemini => call.rest.ends_with(":streamGenerateContent").then(|| {
            call.query
                .as_deref()
                .is_some_and(|q| q.split('&').any(|p| p == "alt=sse"))
        }),
        _ => (body.get("stream").and_then(Value::as_bool) == Some(true)).then_some(true),
    }
}

/// The `[replay.normalise]` rules on top of the built-in ones.
pub(crate) fn noise(config: &Config) -> dr_strange_replay::Result<Noise> {
    claude_code::noise()?.with_rules(&config.normalise.replace)
}

/// The database and plane a route's runs live in: beside the code plane it
/// names, wherever that is served from; the host's own database otherwise.
pub(crate) fn runs_plane(state: &AppState, name: &str) -> (Arc<Database>, RunsPlane) {
    let runs = RunsPlane::named(name);
    if let Ok(serving) = state.instance.serving(runs.as_str()) {
        return (serving.db, RunsPlane::named(&serving.plane));
    }
    let code = name.strip_suffix("_runs").unwrap_or(name);
    match state.instance.serving(code) {
        Ok(serving) => (serving.db, RunsPlane::of(&serving.plane)),
        Err(_) => (state.db.clone(), runs),
    }
}

/// Sends the call to its provider and relays what comes back, whatever it is.
fn forward(relay: &Relay, call: &Incoming) -> Result<Outgoing, Outgoing> {
    let mut response = send(relay, call)?;
    let mut out = head(&response);
    out.body = read_whole(relay, call, &mut response)?;
    Ok(out)
}

/// Sends the call to its provider, the named headers only.
fn send(relay: &Relay, call: &Incoming) -> Result<ureq::http::Response<ureq::Body>, Outgoing> {
    let upstream = &relay.options.config.upstream;
    let base = match call.format {
        Format::Anthropic => &upstream.anthropic,
        Format::OpenAi | Format::Responses => &upstream.openai,
        Format::Gemini => &upstream.gemini,
    };
    let mut url = format!("{}/{}", base.trim_end_matches('/'), call.rest);
    if let Some(q) = &call.query {
        url.push('?');
        url.push_str(q);
    }
    let limit = relay.options.config.upstream_timeout(call.format);
    let unreachable = |what: String| error(call.format, StatusCode::BAD_GATEWAY, &what);
    let parsed = url::Url::parse(&url).map_err(|e| {
        unreachable(format!(
            "the upstream for {} is not a URL: {e}",
            call.format.as_str()
        ))
    })?;
    let config = relay
        .network
        .apply(ureq::Agent::config_builder(), Destination::of(&parsed))
        .map_err(|e| unreachable(e.to_string()))?
        .http_status_as_error(false)
        .timeout_global(Some(limit.secs.duration()))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut request = ureq::http::Request::builder()
        .method(call.method.as_str())
        .uri(parsed.as_str());
    for name in FORWARDED {
        for value in call.headers.get_all(*name) {
            request = request.header(*name, value.as_bytes());
        }
    }
    let request = request
        .body(call.body.to_vec())
        .map_err(|e| unreachable(e.to_string()))?;
    let host = parsed.host_str().unwrap_or_default();
    agent.run(request).map_err(|e| match e {
        ureq::Error::Timeout(_) => timed_out(call.format, host, &limit),
        e => unreachable(format!("{host} did not answer: {e}")),
    })
}

/// A call its provider did not answer in time, naming the limit and where it is set.
fn timed_out(format: Format, host: &str, limit: &UpstreamTimeout) -> Outgoing {
    error(
        format,
        StatusCode::GATEWAY_TIMEOUT,
        &format!(
            "{host} did not answer within {} s; raise `{}` in drsg.toml for slower answers",
            limit.secs.get(),
            limit.setting
        ),
    )
}

/// A provider's status and the headers relayed back, with no body yet.
fn head(response: &ureq::http::Response<ureq::Body>) -> Outgoing {
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut headers = Vec::new();
    for name in RETURNED {
        for value in response.headers().get_all(*name) {
            if let Ok(v) = HeaderValue::from_bytes(value.as_bytes()) {
                headers.push((HeaderName::from_static(name), v));
            }
        }
    }
    Outgoing {
        status,
        headers,
        body: Vec::new(),
    }
}

fn read_whole(
    relay: &Relay,
    call: &Incoming,
    response: &mut ureq::http::Response<ureq::Body>,
) -> Result<Vec<u8>, Outgoing> {
    response
        .body_mut()
        .with_config()
        .limit(MAX_ANSWER)
        .read_to_vec()
        .map_err(|e| match e {
            ureq::Error::Timeout(_) => timed_out(
                call.format,
                "the provider",
                &relay.options.config.upstream_timeout(call.format),
            ),
            e => error(
                call.format,
                StatusCode::BAD_GATEWAY,
                &format!("reading the answer: {e}"),
            ),
        })
}

/// An error in the body shape the format's clients read.
///
/// 422 rather than 409 for a refusal: every official SDK retries a 409.
fn error(format: Format, status: StatusCode, message: &str) -> Outgoing {
    let body = match format {
        Format::Anthropic => {
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
        }
        Format::OpenAi | Format::Responses => {
            json!({"error": {"message": message, "type": "invalid_request_error", "code": "drsg_replay"}})
        }
        Format::Gemini => {
            json!({"error": {"code": status.as_u16(), "message": message, "status": "FAILED_PRECONDITION"}})
        }
    };
    Outgoing {
        status,
        headers: vec![(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body: body.to_string().into_bytes(),
    }
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod lean_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn relay() -> Relay {
        Relay::new(ReplayOptions::default()).unwrap()
    }

    fn last(run: &str, policy: Policy) -> LastAnswer {
        LastAnswer {
            answer: format!("msg:{run}"),
            run: format!("run:proxy:{run}"),
            name: run.to_string(),
            source: None,
            policy,
        }
    }

    fn read(path: &str) -> Vec<(String, String)> {
        vec![("read".into(), sorted_json(&json!({"path": path})))]
    }

    fn reading(args: &Value) -> ToolCall<'_> {
        ToolCall {
            server: "fs",
            tool: "read",
            args,
        }
    }

    fn claim(relay: &Relay, path: &str, session: Option<&str>) -> Claimed {
        relay
            .claim("p", reading(&json!({"path": path})), session)
            .unwrap()
    }

    /// A request handing `said` back to a `read` of `path`.
    fn handing_back(path: &str, said: &str) -> wire::Request {
        let body = json!({"model": "m", "messages": [
            {"role": "user", "content": "read it"},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "mcp__fs__read", "arguments": format!("{{\"path\":\"{path}\"}}")}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": said}]});
        Format::OpenAi
            .request(&body, &mut CallIds::default(), &Noise::none())
            .unwrap()
    }

    fn result(said: &str) -> Value {
        json!({"content": [{"type": "text", "text": said}]})
    }

    fn kept(path: &str, said: &str) -> Kept {
        Kept {
            server: "fs".into(),
            tool: "read".into(),
            args: json!({"path": path}),
            result: result(said),
        }
    }

    #[test]
    fn a_tool_call_goes_to_the_latest_answer_that_asked_for_it() {
        let relay = relay();
        let x = json!({"path": "x"});
        relay.remember("p", last("a", Policy::Record), read("x"), true);
        relay.remember("p", last("b", Policy::Record), read("x"), true);
        relay.remember("p", last("c", Policy::Record), read("y"), true);
        let claimed =
            |relay: &Relay, args: &Value| relay.claim("p", reading(args), None).map(|c| c.last.run);
        assert_eq!(
            claimed(&relay, &x).as_deref(),
            Some("run:proxy:b"),
            "not c, the latest answer"
        );
        assert_eq!(
            claimed(&relay, &x).as_deref(),
            Some("run:proxy:a"),
            "b's call was made"
        );
        assert_eq!(claimed(&relay, &x), None, "no answer has it open");
        relay.remember(
            "p",
            last("d", Policy::Record),
            vec![("mcp__fs__read".into(), sorted_json(&x))],
            true,
        );
        assert_eq!(
            claimed(&relay, &x).as_deref(),
            Some("run:proxy:d"),
            "named for the model with its server"
        );
    }

    #[test]
    fn a_session_keeps_to_its_own_run_and_a_new_one_avoids_runs_others_hold() {
        let relay = relay();
        relay.remember("p", last("a", Policy::Record), read("x"), true);
        relay.remember("p", last("b", Policy::Record), read("x"), true);
        let first = claim(&relay, "x", Some("s1"));
        assert_eq!(first.last.run, "run:proxy:b", "the latest");
        assert!(first.guessed, "two runs had the call open");
        let second = claim(&relay, "x", Some("s2"));
        assert_eq!(second.last.run, "run:proxy:a");
        assert!(!second.guessed, "only one was left");

        relay.remember("p", last("a", Policy::Record), read("x"), true);
        relay.remember("p", last("b", Policy::Record), read("x"), true);
        let own = claim(&relay, "x", Some("s2"));
        assert_eq!(
            own.last.run, "run:proxy:a",
            "s2's run, though b's answer is later"
        );
        assert!(!own.guessed);

        relay.remember("p", last("c", Policy::Record), read("x"), true);
        relay.remember("p", last("a", Policy::Record), read("x"), true);
        let fresh = claim(&relay, "x", Some("s3"));
        assert_eq!(
            fresh.last.run, "run:proxy:c",
            "b and a are held by other sessions"
        );
        assert!(
            relay
                .claim("p", reading(&json!({"path": "y"})), None)
                .is_none()
        );
        relay.remember(
            "p",
            last("d", Policy::Record),
            vec![("mcp__fs__read".into(), sorted_json(&json!({"path": "z"})))],
            true,
        );
        let prefixed = claim(&relay, "z", None);
        assert_eq!(
            prefixed.last.run, "run:proxy:d",
            "named for the model with its server"
        );
    }

    #[test]
    fn a_replayed_answer_waits_until_an_older_agents_identical_call_is_made() {
        let relay = Arc::new(relay());
        relay.tooled("p");
        let asked = Instant::now();
        relay.remember("p", last("a", Policy::Replay), read("x"), true);
        let seq = relay.remember("p", last("b", Policy::Replay), read("x"), false);
        let held = {
            let relay = relay.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                relay.hold("p", seq, asked);
                started.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            claim(&relay, "x", None).last.run,
            "run:proxy:a",
            "not the held answer, though it is the latest"
        );
        let waited = held.join().unwrap();
        assert!(
            waited >= Duration::from_millis(150) && waited < HOLD,
            "{waited:?}"
        );
        assert_eq!(
            claim(&relay, "x", None).last.run,
            "run:proxy:b",
            "sent once let go"
        );
    }

    #[test]
    fn an_answer_is_held_only_for_a_shared_call_given_to_another_replay_while_it_waited() {
        let quick = |relay: &Relay, seq: u64, asked: Instant| {
            let started = Instant::now();
            relay.hold("p", seq, asked);
            assert!(started.elapsed() < Duration::from_millis(100));
        };
        let untooled = relay();
        let asked = Instant::now();
        untooled.remember("p", last("a", Policy::Replay), read("x"), true);
        let seq = untooled.remember("p", last("b", Policy::Replay), read("x"), true);
        quick(&untooled, seq, asked);

        let relay = relay();
        relay.tooled("p");
        relay.remember("p", last("a", Policy::Replay), read("x"), true);
        let asked = Instant::now();
        let seq = relay.remember("p", last("b", Policy::Replay), read("x"), true);
        quick(&relay, seq, asked);

        let asked = Instant::now();
        relay.remember("p", last("c", Policy::Record), read("x"), true);
        relay.remember("p", last("d", Policy::Replay), read("y"), true);
        let seq = relay.remember("p", last("e", Policy::Replay), read("x"), true);
        quick(&relay, seq, asked);
    }

    #[test]
    fn a_result_another_agent_hands_back_is_moved_to_that_agents_answer() {
        let relay = relay();
        let filed = |run: &str, said: &str| Filed {
            kept: kept("x", said),
            answer: format!("msg:{run}"),
            run: format!("run:proxy:{run}"),
            when: "t".into(),
        };
        relay.file("p", filed("a", "for b"));
        relay.file("p", filed("b", "for b, too"));
        relay.remember("p", last("b", Policy::Record), read("x"), true);
        let moved = relay.misfiled("p", "run:proxy:b", &handing_back("x", "for b"));
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].0.run, "run:proxy:a");
        assert_eq!(moved[0].1, "msg:b");
        assert!(
            relay
                .misfiled("p", "run:proxy:b", &handing_back("x", "for b"))
                .is_empty(),
            "taken off the list"
        );
        assert!(
            relay
                .misfiled("p", "run:proxy:b", &handing_back("x", "for b, too"))
                .is_empty(),
            "kept where it belongs: taken off, nothing to move"
        );
    }

    #[test]
    fn a_refusal_names_a_result_served_for_a_call_more_than_one_agent_had_open() {
        let relay = relay();
        assert!(relay.crossed("p", &handing_back("x", "for a")).is_none());
        relay.guess("p", kept("x", "for a"));
        let note = relay.crossed("p", &handing_back("x", "for b")).unwrap();
        assert!(note.contains("more than one agent"), "{note}");
        assert!(note.contains("`read` {\"path\":\"x\"}"), "{note}");
        assert!(relay.crossed("p", &handing_back("y", "for a")).is_none());
        relay.unbind("p");
        assert!(relay.crossed("p", &handing_back("x", "for a")).is_none());
    }

    #[test]
    fn a_call_id_answers_from_two_runs_issued_binds_neither() {
        let relay = relay();
        relay.bind("p", &["call_0".into(), "call_a".into()], "group");
        relay.bind("p", &["call_0".into(), "call_b".into()], "group~2");
        let (own, avoid) = relay.binding("p", ["call_0"].into_iter());
        assert_eq!(own, None, "issued by both");
        assert_eq!(avoid.len(), 2);
        relay.bind("p", &["call_0".into()], "group");
        assert_eq!(
            relay.binding("p", ["call_0"].into_iter()).0,
            None,
            "and stays so"
        );
        let (own, _) = relay.binding("p", ["call_b"].into_iter());
        assert_eq!(own.as_deref(), Some("group~2"));
    }

    #[test]
    fn a_call_carrying_ids_from_two_runs_binds_neither_in_any_order() {
        let relay = relay();
        relay.bind("p", &["call_a".into()], "group");
        relay.bind("p", &["call_b".into()], "group~2");
        for ids in [["call_a", "call_b"], ["call_b", "call_a"]] {
            let (own, avoid) = relay.binding("p", ids.into_iter());
            assert_eq!(own, None, "{ids:?}");
            assert_eq!(avoid.len(), 2, "{ids:?}");
        }
        let (own, _) = relay.binding("p", ["call_a", "call_a", "unbound"].into_iter());
        assert_eq!(
            own.as_deref(),
            Some("group"),
            "one run, however often named"
        );
    }

    #[test]
    fn no_call_goes_to_a_run_that_moved_on_or_is_being_replayed() {
        let relay = relay();
        relay.remember("p", last("a", Policy::Record), read("x"), true);
        relay.remember("p", last("a", Policy::Record), Vec::new(), true);
        relay.remember("p", last("b", Policy::Record), read("x"), true);
        let replayed = LastAnswer {
            source: Some("b".into()),
            ..last("c", Policy::Replay)
        };
        relay.remember("p", replayed, read("x"), true);
        assert_eq!(claim(&relay, "x", None).last.run, "run:proxy:c");
        assert_eq!(
            relay
                .claim("p", reading(&json!({"path": "x"})), None)
                .map(|c| c.last.run),
            None,
            "a moved on, and b is being replayed"
        );
    }
}
