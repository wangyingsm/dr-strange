//! Reading rollouts a pipeline records itself: the format for a target that
//! keeps no record of its own — a VM a script copies a binary to, a service a
//! job restarts — and for any CI the other readers do not cover.
//!
//! One record per rollout, as a JSON object; an array of them, or several
//! documents back to back (JSON lines), read as one list:
//!
//! ```json
//! {"id": "412", "workload": "vm/billing", "environment": "prod",
//!  "commit": "9f2c1b7", "status": "succeeded", "at": "2026-12-04T10:00:00Z"}
//! ```
//!
//! `id`, `workload` and `environment` are required, since a record has no
//! other identity: its key is `deploy/generic/<environment>/<workload>/<id>`,
//! so a build number reused by two jobs names two rollouts. A field this
//! reader does not know is refused, as is a status it cannot place, so a
//! misspelling fails the step that wrote it rather than vanishing.

use anyhow::{Context, Result, bail};
use dr_strange_core::time::rfc3339_to_epoch_ms;
use serde::Deserialize;
use serde_json::Value;

use super::{Event, EventId, Source, Status, WorkloadMatch, WorkloadRef};

/// Read every record in `text`: one object, an array, or several back to back.
pub fn read(text: &str) -> Result<Vec<Event>> {
    let mut out = Vec::new();
    for doc in serde_json::Deserializer::from_str(text).into_iter::<Value>() {
        let doc = doc.context(
            "not a generic rollout record — expected {\"id\", \"workload\", \"environment\", …}, \
             an array of them, or one per line",
        )?;
        let records = match doc {
            Value::Array(items) => items,
            one @ Value::Object(_) => vec![one],
            other => bail!("expected a rollout record or an array of them, got {other}"),
        };
        for r in records {
            let n = out.len() + 1;
            let r: Record = serde_json::from_value(r)
                .with_context(|| format!("rollout record {n} of the export"))?;
            out.push(event(r)?);
        }
    }
    if out.is_empty() {
        bail!("the export holds no rollout record");
    }
    Ok(out)
}

fn event(r: Record) -> Result<Event> {
    let id = r.id.text();
    let what = format!("record {id}");
    for (field, value) in [
        ("id", id.as_str()),
        ("workload", r.workload.as_str()),
        ("environment", r.environment.as_str()),
    ] {
        if value.trim().is_empty() {
            bail!("{what}: `{field}` is empty");
        }
    }
    let at_ms = match r.at.as_deref() {
        Some(at) => Some(
            rfc3339_to_epoch_ms(at)
                .with_context(|| format!("{what}: `at` is not an RFC 3339 time: {at}"))?,
        ),
        None => None,
    };
    let status = match r.status.as_deref() {
        Some(s) => status(s).with_context(|| {
            format!(
                "{what}: unknown status `{s}` — succeeded, failed, in_progress, canceled or unknown"
            )
        })?,
        None => Status::Unknown,
    };
    Ok(Event {
        source: Source::Generic,
        id: EventId::new(format!("{}/{}/{id}", r.environment, r.workload)),
        environment: Some(r.environment),
        workload: Some(WorkloadRef {
            key: r.workload,
            matched_by: WorkloadMatch::Reported,
        }),
        sequence: r.sequence.or_else(|| id.parse().ok()),
        at_ms,
        status,
        images: r.images,
        revision: r.commit,
        config_revision: None,
        change_cause: r.cause,
    })
}

/// A record's status, in its own words or the forges'.
fn status(s: &str) -> Option<Status> {
    Some(match s {
        "succeeded" | "success" => Status::Succeeded,
        "failed" | "failure" | "error" => Status::Failed,
        "in_progress" | "running" | "pending" => Status::InProgress,
        "canceled" | "cancelled" | "skipped" => Status::Canceled,
        "unknown" => Status::Unknown,
        _ => return None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: Id,
    workload: String,
    environment: String,
    commit: Option<String>,
    status: Option<String>,
    at: Option<String>,
    #[serde(default)]
    images: Vec<String>,
    sequence: Option<i64>,
    cause: Option<String>,
}

/// A build number or a pipeline id, written either way.
#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
    Number(i64),
    Text(String),
}

impl Id {
    fn text(&self) -> String {
        match self {
            Id::Number(n) => n.to_string(),
            Id::Text(s) => s.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
