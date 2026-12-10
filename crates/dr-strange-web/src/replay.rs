//! The replay routes (ROADMAP §19, R3): a model API relayed through `drsg
//! serve`, each call recorded into a runs plane or answered from one.
//!
//! An agent under test changes nothing but its base URL, so everything the
//! relay needs is in the path: `/replay/{plane}/{policy}/{format}/…`, the rest
//! being the provider's own path. The policy is `record` (always ask the
//! model), `replay` (serve a recorded answer, else ask and record), `strict`
//! (serve one, else refuse) or `pin:{run}` (serve that run's answers, else ask
//! and record). `POST /replay/{plane}/run/{name}` names the runs that follow;
//! `POST /replay/{plane}/run` goes back to telling them apart by conversation.
//!
//! The routes forward the caller's own API key, so they answer loopback peers
//! only, and only requests no browser page could have sent: a loopback `Host`
//! (no DNS rebinding) and no `Origin`. Keys are forwarded, never recorded:
//! only bodies reach the plane.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ahash::AHashMap;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path as AxumPath, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use dr_strange_core::Database;
use dr_strange_net::{Destination, Network, NetworkConfig};
use dr_strange_replay::canon::CallIds;
use dr_strange_replay::config::Config;
use dr_strange_replay::fold::RunsPlane;
use dr_strange_replay::live::{self, Call, Format, Recorder, Served};
use dr_strange_replay::lookup::{self, Ask, Lookup, Miss};
use dr_strange_replay::noise::Noise;
use dr_strange_replay::sig::Signatures;
use dr_strange_replay::{claude_code, wire};
use serde_json::{Value, json};

use crate::server::AppState;

/// The replay settings `serve` runs with.
#[derive(Debug, Clone, Default)]
pub struct ReplayOptions {
    /// The `[replay]` section.
    pub config: Config,
    /// `[network]`: the proxy calls to a provider take, the environment winning.
    pub network: NetworkConfig,
}

/// What the replay routes share: their options and the run each plane is told.
pub(crate) struct Relay {
    options: ReplayOptions,
    network: Network,
    declared: Mutex<AHashMap<String, String>>,
}

impl Relay {
    /// Checks the options can be used at all, so a bad rule fails `serve` at start.
    pub(crate) fn new(options: ReplayOptions) -> anyhow::Result<Self> {
        noise(&options.config)?;
        Ok(Self {
            network: Network::resolve(&options.network)?,
            options,
            declared: Mutex::new(AHashMap::new()),
        })
    }

    fn declared(&self, plane: &str) -> Option<String> {
        self.declared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(plane)
            .cloned()
    }
}

/// How long a provider may take to answer one call.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(600);
/// The largest answer relayed.
const MAX_ANSWER: u64 = 64 * 1024 * 1024;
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

/// The replay routes.
pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/replay/{plane}/run", post(clear))
        .route("/replay/{plane}/run/", post(clear))
        .route("/replay/{plane}/run/{name}", post(declare))
        .route("/replay/{plane}/{policy}/{format}/{*rest}", any(relay))
}

/// How a call is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Policy {
    Record,
    Replay,
    Strict,
    Pin(String),
}

impl Policy {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "record" => Some(Policy::Record),
            "replay" => Some(Policy::Replay),
            "strict" => Some(Policy::Strict),
            _ => text
                .strip_prefix("pin:")
                .filter(|run| !run.is_empty())
                .map(|run| Policy::Pin(run.to_string())),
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
    axum::Json(json!({"plane": plane, "run": null})).into_response()
}

/// Refuses a peer off loopback, a non-loopback `Host`, and any browser page.
fn guard(request: &Request) -> Result<(), &'static str> {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    if !peer.is_some_and(|ip| ip.is_loopback()) {
        return Err("the replay routes answer this machine only");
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

fn refuse(why: &str) -> Response {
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
            format!("`{policy}` is not a replay policy: record, replay, strict or pin:<run>"),
        )
            .into_response();
    };
    let Some(format) = Format::parse(&format) else {
        return (
            StatusCode::NOT_FOUND,
            format!("`{format}` is not a format: anthropic, openai or gemini"),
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
    match tokio::task::spawn_blocking(move || answer(&state, &incoming)).await {
        Ok(out) => out.into_response(),
        Err(e) => {
            tracing::error!(error = %e, "replay relay task failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "relay task failed").into_response()
        }
    }
}

/// Answers one call: from the plane, from the model, or with a refusal.
fn answer(state: &AppState, call: &Incoming) -> Outgoing {
    let relay = &state.relay;
    let Some(model) = recordable(call) else {
        return forward(relay, call).unwrap_or_else(|e| e);
    };
    if streams(call) {
        return forward(relay, call).unwrap_or_else(|e| e);
    }
    let Ok(body) = serde_json::from_slice::<Value>(&call.body) else {
        return error(
            call.format,
            StatusCode::BAD_REQUEST,
            "the request body is not JSON",
        );
    };
    let noise = match noise(&relay.options.config) {
        Ok(n) => n,
        Err(e) => {
            return error(
                call.format,
                StatusCode::INTERNAL_SERVER_ERROR,
                &e.to_string(),
            );
        }
    };
    let mut ids = CallIds::default();
    let mut request = match call.format.request(&body, &mut ids, &noise) {
        Ok(r) => r,
        Err(e) => return error(call.format, StatusCode::BAD_REQUEST, &e.to_string()),
    };
    if request.model.is_none() {
        request.model = model;
    }
    let (db, plane) = runs_plane(state, &call.plane);
    let pin = match &call.policy {
        Policy::Pin(run) => Some(run.as_str()),
        _ => None,
    };
    if call.policy != Policy::Record {
        let ask = Ask {
            plane: &plane,
            format: call.format,
            pin,
        };
        match lookup::lookup(&db, &ask, &request) {
            Ok(Lookup::Hit(hit)) => {
                let raw = hit.raw.into_bytes();
                let run = record(
                    state,
                    call,
                    &Recorded {
                        db: &db,
                        plane: &plane,
                        request: &request,
                        ids,
                        noise: &noise,
                        raw: &raw,
                        served: Served::Replay,
                    },
                );
                return Outgoing {
                    status: StatusCode::OK,
                    headers: told(run.as_deref(), Served::Replay),
                    body: raw,
                };
            }
            Ok(Lookup::Miss(miss)) if call.policy == Policy::Strict => {
                return refused(call.format, &miss);
            }
            Ok(Lookup::Miss(_)) => {}
            Err(e) => {
                return error(
                    call.format,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &e.to_string(),
                );
            }
        }
    }
    let mut out = match forward(relay, call) {
        Ok(out) => out,
        Err(failed) => return failed,
    };
    if out.status.is_success() {
        let run = record(
            state,
            call,
            &Recorded {
                db: &db,
                plane: &plane,
                request: &request,
                ids,
                noise: &noise,
                raw: &out.body,
                served: Served::Live,
            },
        );
        out.headers.extend(told(run.as_deref(), Served::Live));
    }
    out
}

/// One answer to fold, and where.
struct Recorded<'a> {
    db: &'a Database,
    plane: &'a RunsPlane,
    request: &'a wire::Request,
    ids: CallIds,
    noise: &'a Noise,
    raw: &'a [u8],
    served: Served,
}

/// Folds an answer into its run; a failure is logged, never the caller's.
fn record(state: &AppState, call: &Incoming, r: &Recorded<'_>) -> Option<String> {
    let mut ids = r.ids.clone();
    let folded = (|| -> anyhow::Result<String> {
        let body: Value = serde_json::from_slice(r.raw)?;
        let response = call.format.response(&body, &mut ids, r.noise)?;
        let raw = String::from_utf8_lossy(r.raw);
        let signatures = Signatures::new(state.relay.options.config.signature.clone());
        let declared = state.relay.declared(&call.plane);
        let rules = r.noise.fingerprint();
        let recorder = Recorder {
            plane: r.plane,
            declared: declared.as_deref(),
            signatures: &signatures,
            rules: rules.as_deref(),
        };
        let at = dr_strange_core::time::epoch_ms_to_rfc3339(now_ms());
        let request_id = call.format.response_id(&body).unwrap_or_default();
        let done = live::append(
            r.db,
            &recorder,
            &Call {
                format: call.format,
                request: r.request,
                response: &response,
                raw: &raw,
                request_id: &request_id,
                at: &at,
                served: r.served,
            },
        )?;
        Ok(done.run)
    })();
    match folded {
        Ok(run) => Some(run),
        Err(e) => {
            tracing::warn!(plane = %call.plane, error = %e, "a relayed call was not recorded");
            None
        }
    }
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
        Format::Gemini => {
            let (_, model) = rest.split_once("models/")?;
            let (model, verb) = model.split_once(':')?;
            matches!(verb, "generateContent" | "streamGenerateContent")
                .then(|| Some(model.to_string()))
        }
    }
}

/// Whether the call asks for a stream of events rather than one body.
fn streams(call: &Incoming) -> bool {
    match call.format {
        Format::Gemini => call.rest.ends_with(":streamGenerateContent"),
        _ => serde_json::from_slice::<Value>(&call.body)
            .ok()
            .and_then(|b| b.get("stream").and_then(Value::as_bool))
            .unwrap_or(false),
    }
}

/// The `[replay.normalise]` rules on top of the built-in ones.
fn noise(config: &Config) -> dr_strange_replay::Result<Noise> {
    claude_code::noise()?.with_rules(&config.normalise.replace)
}

/// The database and plane a route's runs live in: beside the code plane it
/// names, wherever that is served from; the host's own database otherwise.
fn runs_plane(state: &AppState, name: &str) -> (Arc<Database>, RunsPlane) {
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
    let upstream = &relay.options.config.upstream;
    let base = match call.format {
        Format::Anthropic => &upstream.anthropic,
        Format::OpenAi => &upstream.openai,
        Format::Gemini => &upstream.gemini,
    };
    let mut url = format!("{}/{}", base.trim_end_matches('/'), call.rest);
    if let Some(q) = &call.query {
        url.push('?');
        url.push_str(q);
    }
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
        .timeout_global(Some(UPSTREAM_TIMEOUT))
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
    let mut response = agent.run(request).map_err(|e| {
        unreachable(format!(
            "{} did not answer: {e}",
            parsed.host_str().unwrap_or_default()
        ))
    })?;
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
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_ANSWER)
        .read_to_vec()
        .map_err(|e| unreachable(format!("reading the answer: {e}")))?;
    Ok(Outgoing {
        status,
        headers,
        body,
    })
}

/// A strict replay's refusal, naming what was recorded where the call left it.
fn refused(format: Format, miss: &Miss) -> Outgoing {
    error(format, StatusCode::UNPROCESSABLE_ENTITY, &miss.render())
}

/// An error in the body shape the format's clients read.
///
/// 422 rather than 409 for a refusal: every official SDK retries a 409.
fn error(format: Format, status: StatusCode, message: &str) -> Outgoing {
    let body = match format {
        Format::Anthropic => {
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
        }
        Format::OpenAi => {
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

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
