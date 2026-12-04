//! Reading rollouts from a Kubernetes export: `kubectl get rs,controllerrevisions -o json`.
//!
//! A Deployment rolls out by creating a ReplicaSet per pod template, and a
//! StatefulSet or DaemonSet by recording a ControllerRevision; each carries
//! the revision number its owner gave it, the template it rolled out and when
//! it was created. An Argo Rollout owns ReplicaSets the same way under its own
//! annotation. So one export lists the last few rollouts of every workload in
//! it — as many as the owner's `revisionHistoryLimit` keeps (`arch/10-ops.md`
//! §6) — and nothing here pretends it is more.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use dr_strange_core::time::rfc3339_to_epoch_ms;
use serde::Deserialize;

use super::{Event, EventId, Source, Status, WorkloadMatch, WorkloadRef};

/// The annotations an owner numbers its rollouts with, in the order tried.
const REVISION_ANNOTATIONS: &[&str] = &[
    "deployment.kubernetes.io/revision",
    "rollout.argoproj.io/revision",
];
/// The labels that carry a rollout's template hash, in the order tried.
const HASH_LABELS: &[&str] = &[
    "pod-template-hash",
    "controller-revision-hash",
    "rollouts-pod-template-hash",
];
/// Where `kubectl rollout` and `--record` leave the reason for a rollout.
const CHANGE_CAUSE: &str = "kubernetes.io/change-cause";

/// What one export yielded, and what it passed over.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Read {
    /// One event per ReplicaSet or ControllerRevision with an owner.
    pub events: Vec<Event>,
    /// Objects the export held.
    pub items: usize,
    /// Objects of another kind, which record no rollout.
    pub other_kinds: usize,
    /// ReplicaSets and ControllerRevisions no workload owns, so no rollout of one.
    pub no_owner: usize,
}

/// Read an export taken in `environment`: a `List`, or a single object.
pub fn read(text: &str, environment: &str) -> Result<Read> {
    let doc: Document = serde_json::from_str(text)
        .context("not a Kubernetes JSON export — expected the output of `kubectl get … -o json`")?;
    let items = match doc {
        Document::List { items } => items,
        Document::One(object) => vec![*object],
    };
    let mut out = Read {
        items: items.len(),
        ..Read::default()
    };
    for object in items {
        let rollout = match object.kind.as_str() {
            "ReplicaSet" => replica_set(&object),
            "ControllerRevision" => controller_revision(&object),
            _ => {
                out.other_kinds += 1;
                continue;
            }
        };
        match rollout {
            Some(r) => out.events.push(event(&object, r, environment)),
            None => out.no_owner += 1,
        }
    }
    Ok(out)
}

/// What differs between the two kinds before they become one [`Event`].
struct Rollout<'a> {
    owner: &'a Owner,
    sequence: Option<i64>,
    status: Status,
    template: Option<&'a PodSpec>,
}

/// A ReplicaSet: its revision is an annotation, and its replica counts say how far it got.
fn replica_set(object: &Object) -> Option<Rollout<'_>> {
    let sequence = REVISION_ANNOTATIONS
        .iter()
        .find_map(|a| object.metadata.annotations.get(*a))
        .and_then(|v| v.parse().ok());
    let wanted = object.spec.as_ref().and_then(|s| s.replicas).unwrap_or(0);
    let ready = object
        .status
        .as_ref()
        .and_then(|s| s.ready_replicas)
        .unwrap_or(0);
    let status = match wanted {
        0 => Status::Unknown,
        n if ready >= n => Status::Succeeded,
        _ => Status::InProgress,
    };
    Some(Rollout {
        owner: object.owner()?,
        sequence,
        status,
        template: object
            .spec
            .as_ref()
            .and_then(|s| s.template.as_ref())
            .and_then(|t| t.spec.as_ref()),
    })
}

/// A ControllerRevision: its revision is a field, and the template is the patch it stores.
fn controller_revision(object: &Object) -> Option<Rollout<'_>> {
    Some(Rollout {
        owner: object.owner()?,
        sequence: object.revision,
        status: Status::Unknown,
        template: object
            .data
            .as_ref()
            .and_then(|d| d.spec.as_ref())
            .and_then(|s| s.template.as_ref())
            .and_then(|t| t.spec.as_ref()),
    })
}

/// The event one rollout object records.
fn event(object: &Object, r: Rollout<'_>, environment: &str) -> Event {
    let meta = &object.metadata;
    let workload = format!("{}/{}/{}", meta.namespace, r.owner.kind, r.owner.name);
    let hash = HASH_LABELS
        .iter()
        .find_map(|l| meta.labels.get(*l).map(String::as_str))
        .or_else(|| meta.name.rsplit_once('-').map(|(_, h)| h))
        .unwrap_or(&meta.name);
    let seq = r
        .sequence
        .map_or_else(|| "_".to_string(), |s| s.to_string());
    let images = r
        .template
        .map(|t| {
            t.containers
                .iter()
                .chain(&t.init_containers)
                .filter_map(|c| c.image.clone())
                .collect()
        })
        .unwrap_or_default();
    Event {
        source: Source::Kubernetes,
        id: EventId::new(format!("{environment}/{workload}/{seq}-{hash}")),
        environment: Some(environment.to_string()),
        workload: Some(WorkloadRef {
            key: workload,
            matched_by: WorkloadMatch::Owner,
        }),
        sequence: r.sequence,
        at_ms: meta
            .creation_timestamp
            .as_deref()
            .and_then(rfc3339_to_epoch_ms),
        status: r.status,
        images,
        revision: None,
        config_revision: None,
        change_cause: meta.annotations.get(CHANGE_CAUSE).cloned(),
    }
}

/// An export: `kubectl get` of several kinds answers a `List`, of one named object the object.
#[derive(Deserialize)]
#[serde(untagged)]
enum Document {
    List { items: Vec<Object> },
    One(Box<Object>),
}

#[derive(Deserialize)]
struct Object {
    kind: String,
    metadata: Metadata,
    spec: Option<ObjectSpec>,
    status: Option<ObjectStatus>,
    revision: Option<i64>,
    data: Option<ObjectSpecHolder>,
}

impl Object {
    /// The workload that owns it: the controller reference, else the only one.
    fn owner(&self) -> Option<&Owner> {
        let refs = &self.metadata.owner_references;
        refs.iter()
            .find(|o| o.controller == Some(true))
            .or(match refs.as_slice() {
                [only] => Some(only),
                _ => None,
            })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    #[serde(default)]
    name: String,
    #[serde(default = "default_namespace")]
    namespace: String,
    creation_timestamp: Option<String>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    owner_references: Vec<Owner>,
}

fn default_namespace() -> String {
    "default".into()
}

#[derive(Deserialize)]
struct Owner {
    kind: String,
    name: String,
    controller: Option<bool>,
}

#[derive(Deserialize)]
struct ObjectSpec {
    replicas: Option<i64>,
    template: Option<Template>,
}

/// A ControllerRevision's `data`: the owner's spec, as much of it as names the template.
#[derive(Deserialize)]
struct ObjectSpecHolder {
    spec: Option<ObjectSpec>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObjectStatus {
    ready_replicas: Option<i64>,
}

#[derive(Deserialize)]
struct Template {
    spec: Option<PodSpec>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PodSpec {
    #[serde(default)]
    containers: Vec<Container>,
    #[serde(default)]
    init_containers: Vec<Container>,
}

#[derive(Deserialize)]
struct Container {
    image: Option<String>,
}

#[cfg(test)]
mod tests;
