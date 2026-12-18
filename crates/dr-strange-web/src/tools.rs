//! The tool route (ROADMAP §19, R6): what an MCP proxy in front of an agent's
//! tool server asks before a `tools/call`, and tells after.
//!
//! `POST /replay/{plane}/tool/{server}` takes one JSON op:
//!
//! - `{"op": "call", "tool", "args", "session"}` — what to do with a call,
//!   under the policy of the answer that asked for it, `session` naming the
//!   MCP connection it came over: `serve` a recorded
//!   result (`result` stamped with where it came from for an MCP client,
//!   `recorded` exactly as kept), `forward` it to the real server (with a
//!   `ticket` to record the result under), or `refuse` it. A `strict` replay
//!   never forwards.
//! - `{"op": "result", "ticket", "tool", "args", "result"}` — the real
//!   server's result, kept under the answer the ticket names.
//! - `{"op": "server", "initialize", "tools"}` — the server's handshake, kept.
//! - `{"op": "handshake"}` — the kept handshake, so a replay can stand in for
//!   a server it does not start; `null` when none is kept.
//!
//! Like the relay, it answers loopback only.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use dr_strange_replay::tools::{self, At, ToolAnswer, ToolCall};
use serde_json::{Value, json};

use crate::replay::{Filed, Kept, LastAnswer, Policy, guard, refuse, runs_plane};
use crate::server::{AppState, MAX_BODY};

/// The tool route.
pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new().route("/replay/{plane}/tool/{server}", post(op))
}

async fn op(
    State(state): State<Arc<AppState>>,
    AxumPath((plane, server)): AxumPath<(String, String)>,
    request: Request,
) -> Response {
    if let Err(why) = guard(&request) {
        return refuse(why);
    }
    let Ok(body) = axum::body::to_bytes(request.into_body(), MAX_BODY).await else {
        return (StatusCode::PAYLOAD_TOO_LARGE, "the op is too large").into_response();
    };
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, "the op is not JSON").into_response();
    };
    let done = tokio::task::spawn_blocking(move || answer(&state, &plane, &server, &body)).await;
    match done {
        Ok(Ok(out)) => Json(out).into_response(),
        Ok(Err(why)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": why})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "a tool op task failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "tool task failed").into_response()
        }
    }
}

/// One op's answer, or why it cannot be had.
fn answer(state: &AppState, plane: &str, server: &str, body: &Value) -> Result<Value, String> {
    state.relay.tooled(plane);
    let (db, runs) = runs_plane(state, plane);
    let field = |key: &str| body.get(key).cloned().unwrap_or(Value::Null);
    let tool = body.get("tool").and_then(Value::as_str).unwrap_or_default();
    let args = field("arguments");
    let args = if args.is_null() { field("args") } else { args };
    let call = ToolCall {
        server,
        tool,
        args: &args,
    };
    let failed = |e: dr_strange_replay::Error| e.to_string();
    match body.get("op").and_then(Value::as_str) {
        Some("call") => decide(state, plane, call, body["session"].as_str(), |at| {
            tools::lookup(&db, &runs, at, call).map_err(failed)
        }),
        Some("result") => {
            let kept = keep(state, plane, &field("ticket"), call, &field("result"))?;
            Ok(json!({"recorded": kept}))
        }
        Some("server") => {
            tools::record_server(&db, &runs, server, &field("initialize"), &field("tools"))
                .map_err(failed)?;
            Ok(json!({"recorded": true}))
        }
        Some("handshake") => Ok(match tools::server(&db, &runs, server).map_err(failed)? {
            Some((initialize, tools)) => json!({"initialize": initialize, "tools": tools}),
            None => Value::Null,
        }),
        other => Err(format!(
            "`{}` is not an op: call, result, server or handshake",
            other.unwrap_or_default()
        )),
    }
}

/// What to do with a call, under the policy of the answer that asked for it:
/// the one [`Relay::claim`](crate::replay::Relay::claim) finds for `session`,
/// else the plane's last.
pub(crate) fn decide(
    state: &AppState,
    plane: &str,
    call: ToolCall<'_>,
    session: Option<&str>,
    find: impl FnOnce(At<'_>) -> Result<Option<tools::ToolHit>, String>,
) -> Result<Value, String> {
    let claimed = state.relay.claim(plane, call, session);
    let guessed = claimed.as_ref().is_some_and(|c| c.guessed);
    let Some(last) = claimed.map(|c| c.last).or_else(|| state.relay.last(plane)) else {
        return Ok(
            json!({"action": "forward", "why": "no model answer through this plane yet; not recorded"}),
        );
    };
    let forward = |why: &str| json!({"action": "forward", "ticket": ticket(&last), "why": why});
    if last.policy == Policy::Record {
        return Ok(forward("recording"));
    }
    let at = At {
        answer: &last.answer,
        run: last.source.as_deref(),
        pin: last.policy.pin(),
    };
    match find(at)? {
        Some(hit) => {
            let recorded = hit.result.clone();
            if guessed {
                state.relay.guess(plane, kept(call, &recorded));
            }
            let mut result = hit.result;
            if let Some(obj) = result.as_object_mut() {
                obj.insert(
                    "_meta".into(),
                    json!({"drsg": {"replayed_from": hit.run, "derived": hit.derived}}),
                );
            }
            Ok(
                json!({"action": "serve", "result": result, "recorded": recorded,
                "run": hit.run, "derived": hit.derived}),
            )
        }
        None if last.policy.refuses_misses() => Ok(json!({
            "action": "refuse",
            "why": format!("no recorded result for `{}` on `{}` at this answer; a strict or pinned replay does not run tools", call.tool, call.server),
        })),
        None => Ok(forward("no recorded result at this answer")),
    }
}

/// Keeps a live `result` under the answer `ticket` names, and remembers
/// where, so the agent's next call can move it to its own run.
pub(crate) fn keep(
    state: &AppState,
    plane: &str,
    ticket: &Value,
    call: ToolCall<'_>,
    result: &Value,
) -> Result<bool, String> {
    let (Some(answer), Some(run)) = (ticket["answer"].as_str(), ticket["run"].as_str()) else {
        return Err("a result needs the `ticket` its call was given".into());
    };
    let (db, runs) = runs_plane(state, plane);
    let at = At {
        answer,
        run: Some(run),
        pin: None,
    };
    let when = dr_strange_core::time::epoch_ms_to_rfc3339(crate::replay::now_ms());
    let answered = ToolAnswer {
        result,
        when: &when,
    };
    let recorded = tools::record(&db, &runs, at, call, answered).map_err(|e| e.to_string())?;
    if recorded {
        state.relay.file(
            plane,
            Filed {
                kept: kept(call, result),
                answer: answer.to_string(),
                run: run.to_string(),
                when,
            },
        );
    }
    Ok(recorded)
}

fn kept(call: ToolCall<'_>, result: &Value) -> Kept {
    Kept {
        server: call.server.to_string(),
        tool: call.tool.to_string(),
        args: call.args.clone(),
        result: result.clone(),
    }
}

fn ticket(last: &LastAnswer) -> Value {
    json!({"answer": last.answer, "run": last.run})
}
