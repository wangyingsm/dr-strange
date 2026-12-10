//! The OTLP routes (ROADMAP §19, R4): an agent's own telemetry export, folded
//! into a runs plane as it arrives.
//!
//! `POST /replay/{plane}/otlp/v1/logs` and `/v1/traces` take OTLP/HTTP, JSON
//! or protobuf, gzipped or not, so an exporter needs only its endpoint set to
//! `http://127.0.0.1:<port>/replay/<plane>/otlp`. Claude Code's body events
//! arrive as logs; each call they complete is recorded under `claude-code`.
//! What is refused — a body cut at the content limit, a `continue` this server
//! never saw begin — is answered as OTLP's `partial_success`, which the
//! exporter reports. Like the relay, these routes answer loopback only.

use std::io::Read as _;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use dr_strange_replay::fold::Source;
use dr_strange_replay::live::{self, Call, Format, Recorder, Served};
use dr_strange_replay::mirror::{self, Mirror};
use dr_strange_replay::otlp::{self, Encoding, Signal};
use dr_strange_replay::sig::Signatures;

use crate::replay::{guard, noise, refuse, runs_plane};
use crate::server::{AppState, MAX_BODY};

/// The OTLP routes.
pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/replay/{plane}/otlp/v1/logs", post(logs))
        .route("/replay/{plane}/otlp/v1/traces", post(traces))
}

async fn logs(
    State(state): State<Arc<AppState>>,
    AxumPath(plane): AxumPath<String>,
    request: Request,
) -> Response {
    export(state, plane, Signal::Logs, request).await
}

async fn traces(
    State(state): State<Arc<AppState>>,
    AxumPath(plane): AxumPath<String>,
    request: Request,
) -> Response {
    export(state, plane, Signal::Traces, request).await
}

/// What an export came to: how many records were rejected, and why.
struct Outcome {
    rejected: i64,
    why: String,
}

async fn export(state: Arc<AppState>, plane: String, signal: Signal, request: Request) -> Response {
    if let Err(why) = guard(&request) {
        return refuse(why);
    }
    let headers = request.headers();
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let Some(encoding) = Encoding::of(content_type) else {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "OTLP/HTTP is application/json or application/x-protobuf",
        )
            .into_response();
    };
    let gzipped = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
    let Ok(body) = axum::body::to_bytes(request.into_body(), MAX_BODY).await else {
        return (StatusCode::PAYLOAD_TOO_LARGE, "the export is too large").into_response();
    };
    let taken = tokio::task::spawn_blocking(move || {
        let body = if gzipped {
            gunzip(&body)?
        } else {
            body.to_vec()
        };
        take(&state, &plane, signal, encoding, &body)
    })
    .await;
    match taken {
        Ok(Ok(outcome)) => {
            let content_type = match encoding {
                Encoding::Json => "application/json",
                Encoding::Protobuf => "application/x-protobuf",
            };
            (
                [(header::CONTENT_TYPE, HeaderValue::from_static(content_type))],
                otlp::export_response(encoding, signal, outcome.rejected, &outcome.why),
            )
                .into_response()
        }
        Ok(Err(why)) => (StatusCode::BAD_REQUEST, why).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "an OTLP export task failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "export task failed").into_response()
        }
    }
}

fn gunzip(body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(body)
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("the export is not gzip: {e}"))?;
    if out.len() > MAX_BODY {
        return Err("the export is too large once unzipped".into());
    }
    Ok(out)
}

/// Reads an export and records the calls it completes.
fn take(
    state: &AppState,
    plane: &str,
    signal: Signal,
    encoding: Encoding,
    body: &[u8],
) -> Result<Outcome, String> {
    let records = match signal {
        Signal::Logs => otlp::logs(body, encoding).map_err(|e| e.to_string())?,
        Signal::Traces => {
            otlp::spans(body, encoding).map_err(|e| e.to_string())?;
            return Ok(Outcome {
                rejected: 0,
                why: String::new(),
            });
        }
    };
    let config = &state.relay.options.config;
    let noise = noise(config).map_err(|e| e.to_string())?;
    let taken = {
        let mut mirrors = state.relay.mirrors();
        mirrors
            .entry(plane.to_string())
            .or_insert_with(|| Mirror::new(noise.clone()))
            .take(&mirror::body_events(&records))
    };
    let mut why: Vec<String> = taken
        .refused
        .iter()
        .map(|r| format!("{}: {}", r.id, r.reason))
        .collect();
    let (db, runs) = runs_plane(state, plane);
    let signatures = Signatures::new(config.signature.clone());
    let declared = state.relay.declared(plane);
    let rules = noise.fingerprint();
    let recorder = Recorder {
        plane: &runs,
        source: Source::CLAUDE_CODE,
        declared: declared.as_deref(),
        signatures: &signatures,
        rules: rules.as_deref(),
    };
    for call in &taken.calls {
        let appended = live::append(
            &db,
            &recorder,
            &Call {
                format: Format::Anthropic,
                request: &call.request,
                response: &call.response,
                raw: Some(&call.raw),
                request_id: &call.request_id,
                at: &call.at,
                served: Served::Live,
            },
        );
        if let Err(e) = appended {
            why.push(format!("{}: not recorded: {e}", call.request_id));
        }
    }
    for reason in &why {
        tracing::warn!(plane, reason, "an exported call was not recorded");
    }
    Ok(Outcome {
        rejected: i64::try_from(why.len()).unwrap_or(i64::MAX),
        why: why.join("; "),
    })
}
