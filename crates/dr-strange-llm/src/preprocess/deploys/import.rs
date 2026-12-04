//! One import, from an export's text to the ops plane: the reader, the fold
//! and the write. The CLI, the `ops.deploys` method and `POST /ops/deploys`
//! all run this, so a rollout lands the same way whichever door it came in by.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};
use dr_strange_core::compact::ops_plane_name;
use dr_strange_core::{Database, Properties};
use serde::{Deserialize, Serialize};

use super::{
    Event, Report, WorkloadMatch, WorkloadRef, declared, fold, generic, github, gitlab, k8s,
};
use crate::digest::DigestResult;
use crate::preprocess::ops::{drop_dangling, recorded_edge};

/// Whose rollout record an import reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    /// `kubectl get rs,controllerrevisions -A -o json`.
    #[serde(rename = "k8s")]
    Kubernetes,
    /// GitHub deployments: the GraphQL answer, or the REST list.
    #[serde(rename = "github")]
    GitHub,
    /// GitLab deployments: `glab api projects/…/deployments`.
    #[serde(rename = "gitlab")]
    GitLab,
    /// Records a pipeline writes itself, for a target that keeps none.
    #[serde(rename = "generic")]
    Generic,
}

/// What an import reads, and what it is told that the record does not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// Whose record it is.
    pub format: Format,
    /// The environment a Kubernetes export was taken in, which it does not name.
    pub environment: Option<String>,
    /// The GitLab project the deployments belong to, which they do not name.
    pub project: Option<String>,
    /// The workload a forge deployment rolled out, as its key, which it does not name.
    pub workload: Option<String>,
}

/// What the reader found in the export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Read {
    /// Whose record it was.
    pub format: Format,
    /// Rollouts read.
    pub events: usize,
    /// Kubernetes only: objects in the export.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub objects: Option<usize>,
    /// Kubernetes only: objects of a kind that records no rollout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_kinds: Option<usize>,
    /// Kubernetes only: rollouts no controller owns.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_owner: Option<usize>,
    /// GitHub only: whether the answer carried statuses (the REST list does not).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_status: Option<bool>,
}

/// What an applied import changed in the plane.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Written {
    /// Edges the plane already held, and were not drawn twice.
    pub edges_recorded: usize,
    /// Rollouts the plane already held.
    pub rollouts_recorded: usize,
    /// Of those, the ones the source changed and were updated in place.
    pub rollouts_updated: usize,
    /// Edges onto a key nothing declares, left out.
    pub dangling: usize,
    /// Nodes written.
    pub nodes: u64,
    /// Edges written.
    pub edges: u64,
    /// Nodes the plane already held under the same key, left alone.
    pub untouched: usize,
}

/// What an import read, folded and — when applied — wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Imported {
    /// The ops plane it reads and writes.
    pub plane: String,
    /// What the reader found.
    pub read: Read,
    /// What the fold made of it.
    pub folded: Report,
    /// What the write changed; `None` on a dry run.
    pub written: Option<Written>,
}

/// Reads `text` as `what` says, folds it against the ops plane beside
/// `code_plane`, and writes it there when `apply` is set.
pub fn import(
    db: &Database,
    code_plane: &str,
    what: &Import,
    text: &str,
    apply: bool,
) -> Result<Imported> {
    let (mut events, read) = read(what, text)?;
    // A misspelt code plane must not mint a stray `<typo>_ops` beside it.
    db.plane(code_plane)?;
    if let Some(key) = &what.workload {
        for e in events.iter_mut().filter(|e| e.workload.is_none()) {
            e.workload = Some(WorkloadRef {
                key: key.clone(),
                matched_by: WorkloadMatch::Stated,
            });
        }
    }
    let name = ops_plane_name(code_plane);
    let plane = db.plane(&name).ok();
    let folded = fold(&events, &declared(plane.as_ref())?);
    let mut imported = Imported {
        plane: name.clone(),
        read,
        folded: folded.report,
        written: None,
    };
    if !apply {
        return Ok(imported);
    }

    let mut written = Written::default();
    let (mut nodes, mut edges) = (folded.nodes, folded.edges);
    if let Some(plane) = &plane {
        let before = edges.len();
        let mut kept = Vec::with_capacity(before);
        for e in edges.drain(..) {
            if recorded_edge(plane, &e)?.is_none() {
                kept.push(e);
            }
        }
        written.edges_recorded = before - kept.len();
        edges = kept;
        (written.rollouts_recorded, written.rollouts_updated) =
            super::update_recorded(&mut nodes, plane)?;
    }
    if !nodes.is_empty() || !edges.is_empty() {
        if plane.is_none() {
            db.create_plane(&name, Properties::new())?;
        }
        let plane = db.plane(&name)?;
        let mut result = DigestResult {
            nodes,
            edges,
            ..Default::default()
        };
        written.dangling = drop_dangling(&mut result, &plane)?;
        let mut txn = plane.write()?;
        let stats = result.apply(&plane, &mut txn)?;
        txn.commit()?;
        written.nodes = stats.written.nodes;
        written.edges = stats.written.edges;
        written.untouched = stats.skipped.len();
    }
    imported.written = Some(written);
    Ok(imported)
}

/// The events an export holds, and what its reader passed over.
fn read(what: &Import, text: &str) -> Result<(Vec<Event>, Read)> {
    let mut read = Read {
        format: what.format,
        events: 0,
        objects: None,
        other_kinds: None,
        no_owner: None,
        with_status: None,
    };
    let events = match what.format {
        Format::Kubernetes => {
            if what.workload.is_some() {
                bail!("a Kubernetes rollout names its own workload — do not give one");
            }
            let env = what.environment.as_deref().context(
                "a Kubernetes export does not name its cluster — give the environment it was \
                 taken in (prod, staging, …)",
            )?;
            let r = k8s::read(text, env)?;
            read.objects = Some(r.items);
            read.other_kinds = Some(r.other_kinds);
            read.no_owner = Some(r.no_owner);
            r.events
        }
        Format::GitHub => {
            let r = github::read(text)?;
            read.with_status = Some(r.with_status);
            r.events
        }
        Format::GitLab => {
            let project = what.project.as_deref().context(
                "a GitLab deployment does not name its project — give the project as group/name",
            )?;
            gitlab::read(text, project)?
        }
        Format::Generic => {
            let told = [
                ("environment", &what.environment),
                ("project", &what.project),
                ("workload", &what.workload),
            ];
            if let Some((name, _)) = told.iter().find(|(_, v)| v.is_some()) {
                bail!("a generic record names its own {name} — do not give one");
            }
            generic::read(text)?
        }
    };
    read.events = events.len();
    Ok((events, read))
}

impl Imported {
    /// The report, in the words `drsg ops deploys` prints.
    pub fn render(&self) -> String {
        let mut s = String::new();
        self.render_read(&mut s);
        self.render_fold(&mut s);
        let name = &self.plane;
        let Some(w) = &self.written else {
            let _ = writeln!(s, "dry run — pass --apply to write plane '{name}'");
            return s;
        };
        if w.edges_recorded > 0 {
            let _ = writeln!(
                s,
                "  {} edge(s) already recorded, not written again",
                w.edges_recorded
            );
        }
        if w.rollouts_recorded > 0 {
            let _ = writeln!(
                s,
                "  {} rollout(s) already recorded, {} changed since and updated",
                w.rollouts_recorded, w.rollouts_updated
            );
        }
        if w.nodes == 0 && w.edges == 0 && w.untouched == 0 && w.dangling == 0 {
            let _ = writeln!(s, "ops: no new node or edge for plane '{name}'");
            return s;
        }
        if w.dangling > 0 {
            let _ = writeln!(
                s,
                "  {} ops edge(s) named a key this tree does not declare, and were not written",
                w.dangling
            );
        }
        let _ = writeln!(
            s,
            "ops: wrote {} node(s), {} edge(s) → plane '{name}'",
            w.nodes, w.edges
        );
        if w.untouched > 0 {
            let _ = writeln!(s, "  {} already there, left untouched", w.untouched);
        }
        s
    }

    fn render_read(&self, s: &mut String) {
        let r = &self.read;
        let _ = match r.format {
            Format::Kubernetes => writeln!(
                s,
                "deploys: {} rollout(s) in {} object(s); {} of another kind, {} with no owner",
                r.events,
                r.objects.unwrap_or(0),
                r.other_kinds.unwrap_or(0),
                r.no_owner.unwrap_or(0)
            ),
            Format::GitHub => writeln!(s, "deploys: {} GitHub deployment(s)", r.events),
            Format::GitLab => writeln!(s, "deploys: {} GitLab deployment(s)", r.events),
            Format::Generic => writeln!(s, "deploys: {} rollout record(s)", r.events),
        };
        if r.with_status == Some(false) {
            let _ = writeln!(
                s,
                "note: the REST list carries no status, so every event reads unknown — \
                 the GraphQL query carries them"
            );
        }
    }

    fn render_fold(&self, s: &mut String) {
        let r = &self.folded;
        let _ = writeln!(
            s,
            "ops: {} rollout event(s) — {} onto a workload this tree declares, {} naming one it does not",
            r.events, r.deployed, r.undeclared
        );
        let _ = writeln!(
            s,
            "  revision: {} stated by the source, {} from an image tag, {} none",
            r.by_source, r.by_tag, r.no_revision
        );
        let _ = writeln!(
            s,
            "  {} SUPERSEDES edge(s), {} image(s) no manifest declares",
            r.superseded, r.images_minted
        );
        if r.workloads_minted > 0 {
            let _ = writeln!(
                s,
                "  {} workload(s) no manifest declares, minted as reported by the record",
                r.workloads_minted
            );
        }
        if r.ambiguous_tag > 0 {
            let _ = writeln!(
                s,
                "note: {} event(s) ran images whose tags name different revisions, so none was chosen",
                r.ambiguous_tag
            );
        }
        if r.out_of_order > 0 {
            let _ = writeln!(
                s,
                "note: {} event(s) are older than what an earlier import chained, and were left \
                 out of the chain",
                r.out_of_order
            );
        }
        if r.unordered > 0 {
            let _ = writeln!(
                s,
                "note: {} event(s) carry no order, or share one, and were left out of the chain",
                r.unordered
            );
        }
    }
}

#[cfg(test)]
mod tests;
