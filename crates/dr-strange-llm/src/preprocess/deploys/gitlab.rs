//! Reading rollouts from GitLab deployments:
//! `glab api --paginate projects/GROUP%2FPROJECT/deployments`.
//!
//! A deployment names its commit, environment, status and its place in the
//! project's own numbering (`iid`) — but not the project, so the caller says
//! which project the answer is about. Like a GitHub deployment it names no
//! workload (`arch/10-ops.md` §6).

use anyhow::{Context, Result, bail};
use dr_strange_core::time::rfc3339_to_epoch_ms;
use serde::Deserialize;

use super::{Event, EventId, Source, Status};

/// Read the deployments of `project` (its path, `group/name`): one JSON array, or one per page.
pub fn read(text: &str, project: &str) -> Result<Vec<Event>> {
    let project = project.trim_matches('/');
    if project.is_empty() {
        bail!("a GitLab deployment does not name its project — give the project path");
    }
    let mut out = Vec::new();
    for page in serde_json::Deserializer::from_str(text).into_iter::<Vec<Deployment>>() {
        let page = page.context(
            "not a GitLab deployments answer — expected `glab api projects/…/deployments`",
        )?;
        out.extend(page.into_iter().map(|d| event(project, d)));
    }
    Ok(out)
}

fn event(project: &str, d: Deployment) -> Event {
    Event {
        source: Source::GitLab,
        id: EventId::new(format!("{project}/{}", d.iid)),
        environment: d.environment.map(|e| e.name),
        workload: None,
        sequence: Some(d.iid),
        at_ms: d.created_at.as_deref().and_then(rfc3339_to_epoch_ms),
        status: status(d.status.as_deref()),
        images: Vec::new(),
        revision: d.sha,
        config_revision: None,
        change_cause: None,
    }
}

/// GitLab's deployment status, as the event's.
fn status(status: Option<&str>) -> Status {
    match status {
        Some("success") => Status::Succeeded,
        Some("failed") => Status::Failed,
        Some("created" | "running" | "blocked") => Status::InProgress,
        Some("canceled" | "skipped") => Status::Canceled,
        _ => Status::Unknown,
    }
}

#[derive(Deserialize)]
struct Deployment {
    iid: i64,
    sha: Option<String>,
    created_at: Option<String>,
    status: Option<String>,
    environment: Option<Environment>,
}

#[derive(Deserialize)]
struct Environment {
    name: String,
}

#[cfg(test)]
mod tests;
