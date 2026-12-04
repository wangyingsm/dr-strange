//! Rollouts in, `DeployEvent` nodes out (`arch/10-ops.md` §3, §4, §6).
//!
//! A manifest says what should run; the system that rolled it out says when
//! it began to, what it replaced and whether it finished. Each reader turns
//! one such system's record into [`Event`]s, and [`fold`] turns those into
//! the nodes and edges the ops plane keeps. Nothing here reads a file or the
//! network: the readers do, and the CLI decides when.

pub mod generic;
pub mod github;
pub mod gitlab;
pub mod import;
pub mod k8s;

use std::collections::{BTreeMap, BTreeSet};

use ahash::{AHashMap, AHashSet};
use dr_strange_core::time::epoch_ms_to_rfc3339;
use dr_strange_core::{PlaneHandle, PropDesc, PropValue, Properties, Result};
use dr_strange_image::parse_image;

use crate::digest::{DigestEdge, DigestNode};

/// The stamp a fact folded from a deploy import carries, in place of a plugin's.
const GENERATED_BY: &str = "deploys";
/// The property a rollout's outcome is kept in.
const STATUS: &str = "status";
/// The label a rollout takes.
const DEPLOY_EVENT: &str = "DeployEvent";
/// The label every ops reader mints a workload under.
const WORKLOAD: &str = "Workload";
/// The label every ops reader mints a container image under.
const IMAGE: &str = "Image";
/// A rollout to the workload it rolled out.
const DEPLOYED: &str = "DEPLOYED";
/// A rollout to the image it ran — the edge the manifest readers draw.
const USES_IMAGE: &str = "USES_IMAGE";
/// A rollout to the one it replaced.
const SUPERSEDES: &str = "SUPERSEDES";

/// The system that performed a rollout, and so the namespace of its ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// A ReplicaSet or ControllerRevision.
    Kubernetes,
    /// A GitHub deployment.
    GitHub,
    /// A GitLab deployment.
    GitLab,
    /// A record a pipeline wrote itself.
    Generic,
}

impl Source {
    /// The name a key and the `source` property use.
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Kubernetes => "k8s",
            Source::GitHub => "github",
            Source::GitLab => "gitlab",
            Source::Generic => "generic",
        }
    }
}

/// How a rollout ended, as far as its source has said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// It finished.
    Succeeded,
    /// It failed.
    Failed,
    /// It has not finished yet.
    InProgress,
    /// It was stopped or skipped before it ran to an end.
    Canceled,
    /// The source does not say.
    Unknown,
}

impl Status {
    /// The `status` property's value.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Succeeded => "succeeded",
            Status::Failed => "failed",
            Status::InProgress => "in_progress",
            Status::Canceled => "canceled",
            Status::Unknown => "unknown",
        }
    }
}

/// How an event came to name its workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadMatch {
    /// The source names its owner, which is the workload key exactly.
    Owner,
    /// The import was told which workload it was.
    Stated,
    /// The pipeline's own record names it; minted when no manifest declares it.
    Reported,
}

impl WorkloadMatch {
    /// The `matched_by` value on a `DEPLOYED` edge.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkloadMatch::Owner => "owner",
            WorkloadMatch::Stated => "stated",
            WorkloadMatch::Reported => "reported",
        }
    }
}

/// The workload an event rolled out, and how that is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadRef {
    /// Its key as the manifest readers mint it: `<ns>/<kind>/<name>`.
    pub key: String,
    /// How the event came to name it.
    pub matched_by: WorkloadMatch,
}

/// A rollout's identity within its source, stable across exports.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId(String);

impl EventId {
    /// The source's own identity for one rollout.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The identity as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One rollout, as a reader found it in its source's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The system that performed it.
    pub source: Source,
    /// Its identity in that system.
    pub id: EventId,
    /// Where it went, where the source says.
    pub environment: Option<String>,
    /// What it rolled out, where that is known.
    pub workload: Option<WorkloadRef>,
    /// Its place in its source's own order — a ReplicaSet's revision, a deployment's id.
    pub sequence: Option<i64>,
    /// When it happened, unix-epoch milliseconds, where the source says.
    pub at_ms: Option<i64>,
    /// How it ended.
    pub status: Status,
    /// The image references it ran, one per container.
    pub images: Vec<String>,
    /// The commit the source says it deployed.
    pub revision: Option<String>,
    /// The commit or version of the configuration it applied, never of the code.
    pub config_revision: Option<String>,
    /// Why it was made, where the source records a reason.
    pub change_cause: Option<String>,
}

impl Event {
    /// The node key: `deploy/<source>/<id>`.
    pub fn key(&self) -> String {
        format!("deploy/{}/{}", self.source.as_str(), self.id.as_str())
    }

    /// The `SUPERSEDES` chain it belongs to: its source, its environment, and its workload where
    /// known — one cluster's revision numbers say nothing about another's, nor a forge's ids.
    pub fn chain(&self) -> String {
        let mut chain = self.source.as_str().to_string();
        let workload = self.workload.as_ref().map(|w| w.key.as_str());
        for part in [self.environment.as_deref(), workload]
            .into_iter()
            .flatten()
        {
            chain.push('/');
            chain.push_str(part);
        }
        chain
    }
}

/// What the ops plane already holds that a fold joins against.
#[derive(Debug, Default)]
pub struct Declared {
    /// Workload keys the manifests declare.
    pub workloads: AHashSet<String>,
    /// Image keys already in the plane.
    pub images: AHashSet<String>,
    /// Earlier imports' events, by chain: `(sequence, key)`.
    pub prior: AHashMap<String, Vec<(i64, String)>>,
}

/// What the ops plane declares and what earlier imports wrote; empty before the plane exists.
pub fn declared(plane: Option<&PlaneHandle<'_>>) -> Result<Declared> {
    let mut out = Declared::default();
    let Some(plane) = plane else {
        return Ok(out);
    };
    let keys = |label: &str| -> Result<AHashSet<String>> {
        Ok(plane
            .query()
            .scan_label(label)
            .nodes()?
            .into_iter()
            .filter_map(|n| n.external_key)
            .collect())
    };
    out.workloads = keys(WORKLOAD)?;
    out.images = keys(IMAGE)?;
    for n in plane.query().scan_label(DEPLOY_EVENT).nodes()? {
        let chain = n.properties.get("chain").map(|d| &d.value);
        let seq = n.properties.get("sequence").map(|d| &d.value);
        let (Some(key), Some(PropValue::Str(chain)), Some(PropValue::Int(seq))) =
            (n.external_key.as_deref(), chain, seq)
        else {
            continue;
        };
        let seq = *seq;
        out.prior
            .entry(chain.to_string())
            .or_default()
            .push((seq, key.to_string()));
    }
    Ok(out)
}

/// What a fold made of a batch of events.
#[derive(Debug, Default)]
pub struct Folded {
    /// One `DeployEvent` per distinct event, and an `Image` for each image no reader declared.
    pub nodes: Vec<DigestNode>,
    /// `DEPLOYED`, `USES_IMAGE` and `SUPERSEDES`.
    pub edges: Vec<DigestEdge>,
    /// What was seen, and what could not be linked.
    pub report: Report,
}

/// What a fold saw.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Report {
    /// Distinct events folded.
    pub events: usize,
    /// Events whose workload this tree declares.
    pub deployed: usize,
    /// Events naming a workload this tree does not declare.
    pub undeclared: usize,
    /// Events whose revision the source stated.
    pub by_source: usize,
    /// Events whose revision came from the image tag.
    pub by_tag: usize,
    /// Events with no revision.
    pub no_revision: usize,
    /// Events whose image tags name different revisions, so the tag rule chose none.
    pub ambiguous_tag: usize,
    /// Images minted because no reader declared them.
    pub images_minted: usize,
    /// Workloads a record reported that no manifest declares, minted as such.
    pub workloads_minted: usize,
    /// `SUPERSEDES` edges drawn.
    pub superseded: usize,
    /// Events older than one an earlier import already chained, left unchained.
    pub out_of_order: usize,
    /// Events with no sequence, or sharing one in their chain, left unchained.
    pub unordered: usize,
}

/// Fold rollouts into the ops plane's `DeployEvent` nodes and their edges.
pub fn fold(events: &[Event], declared: &Declared) -> Folded {
    let by_key: BTreeMap<String, &Event> = events.iter().map(|e| (e.key(), e)).collect();
    let mut out = Folded::default();
    out.report.events = by_key.len();
    let mut minted = AHashSet::new();
    let mut reported = AHashSet::new();
    for (key, event) in &by_key {
        let mut props = event_props(event);
        revision(event, &mut props, &mut out.report);
        out.nodes.push(DigestNode {
            key: key.clone(),
            label: DEPLOY_EVENT.into(),
            extra_labels: Vec::new(),
            props,
        });
        workload_edge(key, event, declared, &mut reported, &mut out);
        for reference in &event.images {
            if !declared.images.contains(reference) && minted.insert(reference.clone()) {
                out.nodes.push(image_node(reference));
                out.report.images_minted += 1;
            }
            out.edges.push(edge(key, reference, USES_IMAGE, stamped()));
        }
    }
    chain(&by_key, declared, &mut out);
    out
}

/// The `DEPLOYED` edge where the workload is declared — or reported, and minted —
/// else the count that says why not.
fn workload_edge(
    key: &str,
    event: &Event,
    declared: &Declared,
    reported: &mut AHashSet<String>,
    out: &mut Folded,
) {
    let Some(w) = &event.workload else {
        return;
    };
    if !declared.workloads.contains(&w.key) {
        if w.matched_by != WorkloadMatch::Reported {
            out.report.undeclared += 1;
            return;
        }
        if reported.insert(w.key.clone()) {
            out.nodes.push(reported_workload(&w.key));
            out.report.workloads_minted += 1;
        }
    }
    out.report.deployed += 1;
    let mut props = stamped();
    props.insert(
        "matched_by".into(),
        PropDesc::described(
            "owner: the source names it; stated: the import was told; reported: the pipeline's \
             own record names it",
            PropValue::Str(w.matched_by.as_str().into()),
        ),
    );
    out.edges.push(edge(key, &w.key, DEPLOYED, props));
}

/// Record the revision by the first rule that yields one: the source's own, then the tag.
fn revision(event: &Event, props: &mut Properties, report: &mut Report) {
    let stated = event
        .revision
        .as_deref()
        .map(|r| r.trim().to_ascii_lowercase())
        .filter(|r| !r.is_empty());
    let tagged: BTreeSet<String> = event
        .images
        .iter()
        .filter_map(|i| parse_image(i).revision)
        .collect();
    let (rev, by) = match stated {
        Some(r) => {
            report.by_source += 1;
            (r, "source")
        }
        None if tagged.len() == 1 => {
            report.by_tag += 1;
            (tagged.into_iter().next().unwrap_or_default(), "tag")
        }
        None => {
            report.no_revision += 1;
            report.ambiguous_tag += usize::from(tagged.len() > 1);
            return;
        }
    };
    props.insert(
        "revision".into(),
        PropDesc::described(
            "the commit this rollout ran, as stated — resolved against the history plane when read",
            PropValue::Str(rev),
        ),
    );
    props.insert(
        "matched_by".into(),
        PropDesc::described(
            "source: the deploy system named the commit; tag: the image tag carries it",
            PropValue::Str(by.into()),
        ),
    );
}

/// Draw each new event's `SUPERSEDES` to its predecessor among this batch and earlier imports.
fn chain(by_key: &BTreeMap<String, &Event>, declared: &Declared, out: &mut Folded) {
    let mut chains: BTreeMap<String, Vec<(i64, &str)>> = BTreeMap::new();
    for (key, event) in by_key {
        match event.sequence {
            Some(seq) => chains.entry(event.chain()).or_default().push((seq, key)),
            None => out.report.unordered += 1,
        }
    }
    for (name, mut new) in chains {
        new.sort_unstable();
        let prior: Vec<(i64, &str)> = declared
            .prior
            .get(&name)
            .into_iter()
            .flatten()
            .filter(|(_, k)| !by_key.contains_key(k))
            .map(|(s, k)| (*s, k.as_str()))
            .collect();
        let newest_prior = prior.iter().map(|(s, _)| *s).max();
        let mut all: Vec<(i64, &str)> = prior.iter().copied().chain(new.iter().copied()).collect();
        all.sort_unstable();
        for &(seq, key) in &new {
            if all.iter().filter(|(s, _)| *s == seq).count() > 1 {
                out.report.unordered += 1;
                continue;
            }
            if newest_prior.is_some_and(|p| p > seq) {
                out.report.out_of_order += 1;
                continue;
            }
            if let Some(&(_, before)) = all.iter().rev().find(|(s, _)| *s < seq) {
                out.edges.push(edge(key, before, SUPERSEDES, stamped()));
                out.report.superseded += 1;
            }
        }
    }
}

/// The properties a `DeployEvent` carries besides its revision.
fn event_props(event: &Event) -> Properties {
    let mut props = stamped();
    let mut put = |name: &str, value: PropValue| {
        props.insert(name.into(), PropDesc::new(value));
    };
    put("source", PropValue::Str(event.source.as_str().into()));
    put(STATUS, PropValue::Str(event.status.as_str().into()));
    put("chain", PropValue::Str(event.chain()));
    let text = [
        ("environment", &event.environment),
        ("change_cause", &event.change_cause),
    ];
    for (name, value) in text {
        if let Some(v) = value {
            put(name, PropValue::Str(v.clone()));
        }
    }
    if let Some(w) = &event.workload {
        put("workload", PropValue::Str(w.key.clone()));
    }
    if !event.images.is_empty() {
        let list = event.images.iter().cloned().map(PropValue::Str).collect();
        put("images", PropValue::List(list));
    }
    if let Some(seq) = event.sequence {
        put("sequence", PropValue::Int(seq));
    }
    if let Some(ms) = event.at_ms {
        put("at", PropValue::Str(epoch_ms_to_rfc3339(ms)));
        put("at_ts", PropValue::Int(ms.div_euclid(1000)));
    }
    if let Some(c) = &event.config_revision {
        props.insert(
            "config_revision".into(),
            PropDesc::described(
                "the configuration's commit or version this rollout applied — never the code's",
                PropValue::Str(c.clone()),
            ),
        );
    }
    props
}

/// An `Image` node with exactly the properties the manifest readers write for one.
/// A workload only a pipeline's record names: nothing in the tree declares it.
fn reported_workload(key: &str) -> DigestNode {
    let mut props = stamped();
    props.insert(
        "origin".into(),
        PropDesc::described(
            "named by a pipeline's rollout record; no manifest in this tree declares it",
            PropValue::Str("reported".into()),
        ),
    );
    DigestNode {
        key: key.to_string(),
        label: WORKLOAD.into(),
        extra_labels: Vec::new(),
        props,
    }
}

fn image_node(reference: &str) -> DigestNode {
    let parsed = parse_image(reference);
    let mut props = stamped();
    let mut put = |name: &str, value: &str| {
        props.insert(name.into(), PropDesc::new(PropValue::Str(value.into())));
    };
    put("reference", reference);
    if let Some(registry) = parsed.registry {
        put("registry", registry);
    }
    put("repository", parsed.repository);
    if let Some(tag) = parsed.tag {
        put("tag", tag);
    }
    if let Some(d) = parsed.digest {
        props.insert(
            "digest".into(),
            PropDesc::described(
                "pins the bytes exactly, and says nothing about provenance",
                PropValue::Str(d.into()),
            ),
        );
    }
    if let Some(rev) = parsed.revision {
        props.insert(
            "revision".into(),
            PropDesc::described(
                "a git revision this tag appears to name — the join to a history plane",
                PropValue::Str(rev),
            ),
        );
    }
    DigestNode {
        key: reference.to_string(),
        label: IMAGE.into(),
        extra_labels: Vec::new(),
        props,
    }
}

fn edge(src: &str, dst: &str, ty: &str, props: Properties) -> DigestEdge {
    DigestEdge {
        src: src.to_string(),
        dst: dst.to_string(),
        ty: ty.into(),
        props,
    }
}

/// The provenance stamp, in the shape `_generated_by` already has.
fn stamped() -> Properties {
    let mut props = Properties::new();
    props.insert(
        "_generated_by".into(),
        PropDesc::new(PropValue::Str(GENERATED_BY.into())),
    );
    props
}

/// The properties a recorded rollout takes when an import states it again:
/// what the source says now, except that `unknown` never replaces a status
/// already known — a source that carries none says nothing about it.
pub fn merge_event(held: &Properties, fresh: &Properties) -> Properties {
    let mut merged = fresh.clone();
    let unknown = PropValue::Str(Status::Unknown.as_str().into());
    if fresh.get(STATUS).is_some_and(|s| s.value == unknown)
        && let Some(known) = held.get(STATUS)
    {
        merged.insert(STATUS.into(), known.clone());
    }
    merged
}

/// Writes onto each rollout `plane` already holds what the source changed
/// about it, and drops it from `nodes` — the writer leaves a held key alone.
/// Returns how many held rollouts were stated again, and how many changed.
pub fn update_recorded(
    nodes: &mut Vec<DigestNode>,
    plane: &PlaneHandle<'_>,
) -> Result<(usize, usize)> {
    let mut kept = Vec::with_capacity(nodes.len());
    let mut updates = Vec::new();
    let mut stated = 0;
    for n in nodes.drain(..) {
        let held = match plane.node_by_key(&n.key)? {
            Some(h) if n.label == DEPLOY_EVENT && h.labels.iter().any(|l| l == DEPLOY_EVENT) => h,
            _ => {
                kept.push(n);
                continue;
            }
        };
        stated += 1;
        let changed: Vec<_> = merge_event(&held.properties, &n.props)
            .into_iter()
            .filter(|(key, prop)| held.properties.get(key) != Some(prop))
            .collect();
        if !changed.is_empty() {
            updates.push((held.id, changed));
        }
    }
    *nodes = kept;
    if !updates.is_empty() {
        let mut txn = plane.write()?;
        for (id, changed) in &updates {
            for (key, prop) in changed {
                txn.set_prop(*id, key, prop.clone())?;
            }
        }
        txn.commit()?;
    }
    Ok((stated, updates.len()))
}

#[cfg(test)]
mod tests;
