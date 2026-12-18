//! The pi route (ROADMAP §19, R4): calls pi's extension pushes as they end.
//!
//! `POST /replay/{plane}/pi/v1/calls` takes `{api, request, events, at?}` —
//! the body pi sent and the provider's stream events — and records it under
//! `pi` with the answer its stream assembles to, so a replay can serve it.
//! Like the relay, it answers loopback only.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use dr_strange_replay::canon::CallIds;
use dr_strange_replay::fold::Source;
use dr_strange_replay::live::{self, Call, Recorder, Served};
use dr_strange_replay::pi;
use dr_strange_replay::sig::Signatures;
use serde_json::{Value, json};

use crate::replay::{guard, noise, refuse, runs_plane};
use crate::server::{AppState, MAX_BODY};

/// The pi route.
pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new().route("/replay/{plane}/pi/v1/calls", post(calls))
}

async fn calls(
    State(state): State<Arc<AppState>>,
    AxumPath(plane): AxumPath<String>,
    request: Request,
) -> Response {
    if let Err(why) = guard(&request) {
        return refuse(why);
    }
    let Ok(body) = axum::body::to_bytes(request.into_body(), MAX_BODY).await else {
        return (StatusCode::PAYLOAD_TOO_LARGE, "the call is too large").into_response();
    };
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, "the call is not JSON").into_response();
    };
    let taken = tokio::task::spawn_blocking(move || record(&state, &plane, &body)).await;
    match taken {
        Ok(Ok(run)) => Json(json!({"run": run})).into_response(),
        Ok(Err(why)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": why})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "a pi call task failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "record task failed").into_response()
        }
    }
}

/// Records one pushed call, naming the run it joined.
fn record(state: &AppState, plane: &str, body: &Value) -> Result<String, String> {
    let pushed = pi::pushed(body)?;
    let config = &state.relay.options.config;
    let noise = noise(config).map_err(|e| e.to_string())?;
    let mut ids = CallIds::default();
    let request = pushed
        .format
        .request(&pushed.request, &mut ids, &noise)
        .map_err(|e| e.to_string())?;
    let response = pushed
        .format
        .response(&pushed.answer, &mut ids, &noise)
        .map_err(|e| e.to_string())?;
    let at = body
        .get("at")
        .and_then(Value::as_i64)
        .unwrap_or_else(now_ms);
    let (db, runs) = runs_plane(state, plane);
    let signatures = Signatures::new(config.signature.clone());
    let declared = state.relay.declared(plane);
    let rules = noise.fingerprint();
    let stamp = state.relay.stamper(&db, &runs);
    let raw = pushed.answer.to_string();
    let appended = live::append(
        &db,
        &Recorder {
            plane: &runs,
            source: Source::PI,
            declared: declared.as_deref(),
            signatures: &signatures,
            rules: rules.as_deref(),
            stamp: &stamp,
        },
        &Call {
            format: pushed.format,
            request: &request,
            response: &response,
            raw: Some(&raw),
            request_id: &pushed
                .format
                .response_id(&pushed.answer)
                .unwrap_or_default(),
            at: &dr_strange_core::time::epoch_ms_to_rfc3339(at),
            served: Served::Live,
            replayed_from: None,
            wire: Default::default(),
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(appended.run)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
