//! The HTTP MCP route (ROADMAP §19, R6): `drsg serve` in front of an agent's
//! streamable-HTTP MCP server, named under `[replay.mcp.<name>]`.
//!
//! `/replay/{plane}/mcp/{name}` is the URL the agent's config gives the
//! server. Everything is forwarded as it came except a `tools/call`, which the
//! tool route's rules decide (serve a recorded result, forward it, or refuse
//! it), and the handshake, whose answers are kept. A forwarded call's result is
//! recorded under the answer the plane's agent last got, whether the server
//! answered it as JSON or as an event stream. `GET` opens the server's own
//! event stream, relayed as it arrives.
//!
//! The handshake is always forwarded: the server issues the session a later
//! call carries, so this route cannot stand in for it as the stdio shim does.
//! Like the relay, it answers loopback only.

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path as AxumPath, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use dr_strange_net::Destination;
use dr_strange_replay::tools::{self, At, ToolAnswer, ToolCall};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::replay::{guard, now_ms, refuse, runs_plane};
use crate::server::{AppState, MAX_BODY};

/// Request headers a streamable-HTTP server reads; nothing else is forwarded.
const FORWARDED: &[&str] = &[
    "authorization",
    "accept",
    "content-type",
    "mcp-session-id",
    "mcp-protocol-version",
    "last-event-id",
    "user-agent",
];
/// Response headers a client acts on; nothing else is relayed back.
const RETURNED: &[&str] = &["content-type", "mcp-session-id", "www-authenticate"];
/// How long a server may take to answer one message.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);
/// The largest answer read whole.
const MAX_ANSWER: u64 = 64 * 1024 * 1024;
/// Chunks of a server's event stream held between it and a slow caller.
const STREAM_BUFFER: usize = 64;

/// The HTTP MCP route.
pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new().route("/replay/{plane}/mcp/{name}", any(proxy))
}

/// One message to a server, as the route received it.
struct Message {
    plane: String,
    name: String,
    url: String,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
}

async fn proxy(
    State(state): State<Arc<AppState>>,
    AxumPath((plane, name)): AxumPath<(String, String)>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Response {
    if let Err(why) = guard(&request) {
        return refuse(why);
    }
    let Some(server) = state.relay.options.config.mcp.get(&name) else {
        let why = format!("no `[replay.mcp.{name}]` names this server's url");
        return (StatusCode::NOT_FOUND, why).into_response();
    };
    let mut url = server.url.clone();
    if let Some(q) = query {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&q);
    }
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return (StatusCode::PAYLOAD_TOO_LARGE, "the message is too large").into_response();
    };
    let msg = Message {
        plane,
        name,
        url,
        method: parts.method,
        headers: parts.headers,
        body,
    };
    match tokio::task::spawn_blocking(move || answer(&state, &msg)).await {
        Ok(response) => response,
        Err(e) => {
            tracing::error!(error = %e, "an MCP proxy task failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "proxy task failed").into_response()
        }
    }
}

/// Answers one message: from the plane, or from the server.
fn answer(state: &Arc<AppState>, msg: &Message) -> Response {
    if msg.method == Method::GET {
        return stream(state, msg);
    }
    let parsed: Option<Value> = serde_json::from_slice(&msg.body).ok();
    let rpc = parsed.as_ref().filter(|v| v.get("id").is_some());
    let method = rpc.and_then(|v| v["method"].as_str()).unwrap_or_default();
    let Some(rpc) = rpc.filter(|_| matches!(method, "tools/call" | "initialize" | "tools/list"))
    else {
        return whole(state, msg).map_or_else(|why| bad_gateway(&why), |(r, _)| r);
    };
    let (db, runs) = runs_plane(state, &msg.plane);
    let failed = |e: dr_strange_replay::Error| e.to_string();
    match method {
        "tools/call" => {
            let tool = rpc["params"]["name"].as_str().unwrap_or_default();
            let args = rpc["params"]
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let call = ToolCall {
                server: &msg.name,
                tool,
                args: &args,
            };
            let session = msg
                .headers
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok());
            let decided = crate::tools::decide(state, &msg.plane, call, session, |at| {
                tools::lookup(&db, &runs, at, call).map_err(failed)
            });
            let decided = match decided {
                Ok(d) => d,
                Err(why) => return (StatusCode::INTERNAL_SERVER_ERROR, why).into_response(),
            };
            match decided["action"].as_str() {
                Some("serve") => json_reply(
                    &json!({"jsonrpc": "2.0", "id": rpc["id"], "result": decided["result"]}),
                ),
                Some("refuse") => json_reply(&json!({"jsonrpc": "2.0", "id": rpc["id"],
                    "error": {"code": dr_strange_replay::shim::REFUSED, "message": decided["why"]}})),
                _ => {
                    let (response, body) = match whole(state, msg) {
                        Ok(done) => done,
                        Err(why) => return bad_gateway(&why),
                    };
                    let ticket = &decided["ticket"];
                    if let (Some(answer), Some(run), Some(result)) = (
                        ticket["answer"].as_str(),
                        ticket["run"].as_str(),
                        result_of(&body, &rpc["id"]),
                    ) {
                        let at = At {
                            answer,
                            run: Some(run),
                            pin: None,
                        };
                        let when = dr_strange_core::time::epoch_ms_to_rfc3339(now_ms());
                        let kept = tools::record(
                            &db,
                            &runs,
                            at,
                            call,
                            ToolAnswer {
                                result: &result,
                                when: &when,
                            },
                        );
                        if let Err(e) = kept {
                            tracing::warn!(server = %msg.name, error = %e, "a tool result was not recorded");
                        }
                    }
                    response
                }
            }
        }
        _ => {
            let (response, body) = match whole(state, msg) {
                Ok(done) => done,
                Err(why) => return bad_gateway(&why),
            };
            if let Some(result) = result_of(&body, &rpc["id"]) {
                let kept = tools::server(&db, &runs, &msg.name).ok().flatten();
                let (initialize, tools) = match method {
                    "initialize" => (result, kept.map_or(Value::Null, |(_, t)| t)),
                    _ => (kept.map_or(Value::Null, |(i, _)| i), result),
                };
                if let Err(e) = tools::record_server(&db, &runs, &msg.name, &initialize, &tools) {
                    tracing::warn!(server = %msg.name, error = %e, "a server's handshake was not kept");
                }
            }
            response
        }
    }
}

fn json_reply(body: &Value) -> Response {
    (
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// The `result` of the message answering `id` in a body that is one JSON
/// message or an event stream of them.
fn result_of(body: &[u8], id: &Value) -> Option<Value> {
    let answers = |v: &Value| {
        (v.get("id") == Some(id))
            .then(|| v.get("result").cloned())
            .flatten()
    };
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        return answers(&v);
    }
    let text = String::from_utf8_lossy(body);
    let mut data = String::new();
    for line in text.lines().chain(std::iter::once("")) {
        if let Some(rest) = line.strip_prefix("data:") {
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            data.push('\n');
        } else if line.is_empty() && !data.is_empty() {
            if let Some(found) = serde_json::from_str::<Value>(&data)
                .ok()
                .as_ref()
                .and_then(answers)
            {
                return Some(found);
            }
            data.clear();
        }
    }
    None
}

/// Forwards `msg`, its whole answer returned and handed back.
fn whole(state: &AppState, msg: &Message) -> Result<(Response, Vec<u8>), String> {
    let mut upstream = send(state, msg)?;
    let mut body = Vec::new();
    upstream
        .body_mut()
        .as_reader()
        .take(MAX_ANSWER)
        .read_to_end(&mut body)
        .map_err(|e| format!("reading what `{}` answered: {e}", msg.name))?;
    let mut response = Response::new(Body::from(body.clone()));
    head(&upstream, &mut response);
    Ok((response, body))
}

/// Relays the server's own event stream as it arrives.
fn stream(state: &AppState, msg: &Message) -> Response {
    let mut upstream = match send(state, msg) {
        Ok(u) => u,
        Err(why) => return bad_gateway(&why),
    };
    let (tx, rx) = mpsc::channel::<std::io::Result<Bytes>>(STREAM_BUFFER);
    let mut response = Response::new(Body::empty());
    head(&upstream, &mut response);
    std::thread::spawn(move || {
        let mut reader = upstream.body_mut().as_reader();
        let mut chunk = vec![0; 16 * 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => {
                    if tx
                        .blocking_send(Ok(Bytes::copy_from_slice(&chunk[..n])))
                        .is_err()
                    {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
            }
        }
    });
    *response.body_mut() = Body::from_stream(ReceiverStream::new(rx));
    response
}

/// Copies the server's status and the headers a client acts on.
fn head(upstream: &ureq::http::Response<ureq::Body>, response: &mut Response) {
    *response.status_mut() =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    for name in RETURNED {
        for value in upstream.headers().get_all(*name) {
            if let Ok(v) = HeaderValue::from_bytes(value.as_bytes()) {
                response
                    .headers_mut()
                    .append(HeaderName::from_static(name), v);
            }
        }
    }
}

fn send(state: &AppState, msg: &Message) -> Result<ureq::http::Response<ureq::Body>, String> {
    let parsed = url::Url::parse(&msg.url)
        .map_err(|e| format!("the url of `{}` is not a url: {e}", msg.name))?;
    let config = state
        .relay
        .network()
        .apply(ureq::Agent::config_builder(), Destination::of(&parsed))
        .map_err(|e| e.to_string())?
        .http_status_as_error(false)
        .timeout_global(Some(ANSWER_TIMEOUT))
        .build();
    let mut request = ureq::http::Request::builder()
        .method(msg.method.as_str())
        .uri(parsed.as_str());
    for name in FORWARDED {
        for value in msg.headers.get_all(*name) {
            request = request.header(*name, value.as_bytes());
        }
    }
    let request = request.body(msg.body.to_vec()).map_err(|e| e.to_string())?;
    ureq::Agent::new_with_config(config)
        .run(request)
        .map_err(|e| format!("`{}` did not answer: {e}", msg.name))
}

fn bad_gateway(why: &str) -> Response {
    (StatusCode::BAD_GATEWAY, why.to_string()).into_response()
}
