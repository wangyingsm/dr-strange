//! Reading rollouts from GitHub deployments.
//!
//! Two shapes are read. The REST list — `gh api repos/OWNER/REPO/deployments`
//! — names each deployment's commit, environment and time, but not how it
//! ended: that is a separate call per deployment, so its events say
//! `unknown`. The GraphQL answer to [`QUERY`] carries the statuses in the same
//! response, and is the shape to prefer:
//!
//! ```text
//! gh api graphql -F owner=OWNER -F name=REPO -f query="$QUERY"
//! ```
//!
//! A deployment names an environment and a commit, never a workload, so the
//! events leave it unset; the import is told which workload it was, where it
//! is told (`arch/10-ops.md` §6).

use anyhow::{Context, Result, bail};
use dr_strange_core::time::rfc3339_to_epoch_ms;
use serde::Deserialize;

use super::{Event, EventId, Source, Status};

/// The GraphQL query whose answer [`read`] takes, with `$owner` and `$name` as variables.
pub const QUERY: &str = "query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { nameWithOwner deployments(last: 100) { nodes { databaseId commitOid environment createdAt description state statuses(first: 20) { nodes { state } } } } } }";

/// What one answer yielded.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Read {
    /// One event per deployment.
    pub events: Vec<Event>,
    /// Whether the answer carried statuses; the REST list does not.
    pub with_status: bool,
}

/// Read a REST deployment list or the GraphQL answer to [`QUERY`].
///
/// Several documents back to back are read in turn, as `gh api --paginate` prints one per page.
pub fn read(text: &str) -> Result<Read> {
    let mut out = Read {
        events: Vec::new(),
        with_status: true,
    };
    let mut documents = 0;
    for doc in serde_json::Deserializer::from_str(text).into_iter::<Document>() {
        documents += 1;
        let doc = doc.context(
            "not a GitHub deployments answer — expected `gh api repos/OWNER/REPO/deployments` \
             or the GraphQL answer to the documented query",
        )?;
        match doc {
            Document::Rest(items) => {
                out.with_status = false;
                for item in items {
                    out.events.push(rest_event(item)?);
                }
            }
            Document::Graphql { data } => {
                let Some(repo) = data.repository else {
                    bail!("the GraphQL answer names no repository — check the owner and name");
                };
                out.events.extend(
                    repo.deployments
                        .nodes
                        .into_iter()
                        .map(|d| graphql_event(&repo.name_with_owner, d)),
                );
            }
        }
    }
    if documents == 0 {
        bail!("no GitHub deployments answer — the input is empty");
    }
    Ok(out)
}

/// A REST item; its repository is in its own API URL.
fn rest_event(d: RestDeployment) -> Result<Event> {
    let repo = d
        .url
        .split_once("/repos/")
        .and_then(|(_, rest)| rest.split_once("/deployments"))
        .map(|(repo, _)| repo.to_string())
        .with_context(|| format!("deployment {} has no repository in its url", d.id))?;
    Ok(event(Fields {
        repo,
        id: d.id,
        sha: d.sha,
        environment: d.environment,
        created_at: d.created_at,
        description: d.description,
        status: Status::Unknown,
    }))
}

/// A GraphQL node, its status read from every state it reported.
fn graphql_event(repo: &str, d: GraphqlDeployment) -> Event {
    let states: Vec<&str> = d
        .statuses
        .iter()
        .flat_map(|s| s.nodes.iter().map(|n| n.state.as_str()))
        .chain(d.state.as_deref())
        .collect();
    event(Fields {
        repo: repo.to_string(),
        id: d.database_id,
        sha: d.commit_oid,
        environment: d.environment,
        created_at: d.created_at,
        description: d.description,
        status: status(&states),
    })
}

/// How a deployment ended, from every state it reported: one success outranks
/// the `INACTIVE` GitHub sets once a newer deployment replaces it.
fn status(states: &[&str]) -> Status {
    let any = |names: &[&str]| states.iter().any(|s| names.contains(s));
    if any(&["SUCCESS", "ACTIVE"]) {
        Status::Succeeded
    } else if any(&["FAILURE", "ERROR"]) {
        Status::Failed
    } else if any(&["PENDING", "QUEUED", "IN_PROGRESS", "WAITING"]) {
        Status::InProgress
    } else {
        Status::Unknown
    }
}

/// What both shapes give, before it becomes an [`Event`].
struct Fields {
    repo: String,
    id: i64,
    sha: Option<String>,
    environment: Option<String>,
    created_at: Option<String>,
    description: Option<String>,
    status: Status,
}

fn event(f: Fields) -> Event {
    Event {
        source: Source::GitHub,
        id: EventId::new(format!("{}/{}", f.repo, f.id)),
        environment: f.environment,
        workload: None,
        sequence: Some(f.id),
        at_ms: f.created_at.as_deref().and_then(rfc3339_to_epoch_ms),
        status: f.status,
        images: Vec::new(),
        revision: f.sha,
        config_revision: None,
        change_cause: f.description.filter(|d| !d.is_empty()),
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Document {
    Rest(Vec<RestDeployment>),
    Graphql { data: Data },
}

#[derive(Deserialize)]
struct RestDeployment {
    id: i64,
    url: String,
    sha: Option<String>,
    environment: Option<String>,
    created_at: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize)]
struct Data {
    repository: Option<Repository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name_with_owner: String,
    deployments: Nodes<GraphqlDeployment>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlDeployment {
    database_id: i64,
    commit_oid: Option<String>,
    environment: Option<String>,
    created_at: Option<String>,
    description: Option<String>,
    state: Option<String>,
    statuses: Option<Nodes<StatusNode>>,
}

#[derive(Deserialize)]
struct StatusNode {
    state: String,
}

#[cfg(test)]
mod tests;
