use super::*;
use crate::preprocess::deploys::{Declared, fold};

/// `kubectl get rs,controllerrevisions,pods -A -o json`, trimmed to the fields that matter.
const EXPORT: &str = r#"{
  "apiVersion": "v1",
  "kind": "List",
  "metadata": {"resourceVersion": ""},
  "items": [
    {
      "kind": "ReplicaSet",
      "metadata": {
        "name": "api-7d9f8c6b5", "namespace": "shop",
        "creationTimestamp": "2026-11-30T10:00:00Z",
        "annotations": {
          "deployment.kubernetes.io/revision": "3",
          "kubernetes.io/change-cause": "kubectl set image deployment/api api=ghcr.io/acme/api:sha-3a3b3c3"
        },
        "labels": {"app": "api", "pod-template-hash": "7d9f8c6b5"},
        "ownerReferences": [{"kind": "Deployment", "name": "api", "controller": true}]
      },
      "spec": {
        "replicas": 2,
        "template": {"spec": {
          "containers": [{"name": "api", "image": "ghcr.io/acme/api:sha-3a3b3c3"}],
          "initContainers": [{"name": "mesh", "image": "envoyproxy/envoy:v1.31"}]
        }}
      },
      "status": {"replicas": 2, "readyReplicas": 2}
    },
    {
      "kind": "ReplicaSet",
      "metadata": {
        "name": "api-5c4b3a291", "namespace": "shop",
        "creationTimestamp": "2026-11-28T09:00:00Z",
        "annotations": {"deployment.kubernetes.io/revision": "2"},
        "labels": {"pod-template-hash": "5c4b3a291"},
        "ownerReferences": [{"kind": "Deployment", "name": "api", "controller": true}]
      },
      "spec": {"replicas": 0, "template": {"spec": {"containers": [{"image": "ghcr.io/acme/api:sha-2a2b2c2"}]}}},
      "status": {"replicas": 0}
    },
    {
      "kind": "ReplicaSet",
      "metadata": {
        "name": "web-66f7", "namespace": "shop",
        "annotations": {"rollout.argoproj.io/revision": "9"},
        "labels": {"rollouts-pod-template-hash": "66f7"},
        "ownerReferences": [{"kind": "Rollout", "name": "web", "controller": true}]
      },
      "spec": {"replicas": 3, "template": {"spec": {"containers": [{"image": "ghcr.io/acme/web:git-9e9f9a9"}]}}},
      "status": {"replicas": 3, "readyReplicas": 1}
    },
    {
      "kind": "ReplicaSet",
      "metadata": {"name": "orphan-1", "namespace": "shop"},
      "spec": {"replicas": 1}
    },
    {
      "kind": "ControllerRevision",
      "metadata": {
        "name": "db-6b8d4f", "namespace": "shop",
        "creationTimestamp": "2026-11-01T00:00:00Z",
        "labels": {"controller-revision-hash": "6b8d4f"},
        "ownerReferences": [{"kind": "StatefulSet", "name": "db", "controller": true}]
      },
      "revision": 4,
      "data": {"spec": {"template": {"spec": {"containers": [{"image": "postgres:17"}]}}}}
    },
    {
      "kind": "Pod",
      "metadata": {"name": "api-7d9f8c6b5-x2k4p", "namespace": "shop"}
    }
  ]
}"#;

fn find<'a>(read: &'a Read, workload: &str, sequence: i64) -> &'a Event {
    read.events
        .iter()
        .find(|e| {
            e.workload.as_ref().is_some_and(|w| w.key == workload) && e.sequence == Some(sequence)
        })
        .unwrap_or_else(|| panic!("no event for {workload} at {sequence}"))
}

#[test]
fn a_replica_set_is_a_rollout_of_the_deployment_that_owns_it() {
    let read = read(EXPORT, "prod").unwrap();
    let current = find(&read, "shop/Deployment/api", 3);

    assert_eq!(
        current.key(),
        "deploy/k8s/prod/shop/Deployment/api/3-7d9f8c6b5"
    );
    assert_eq!(current.environment.as_deref(), Some("prod"));
    assert_eq!(
        current.workload.as_ref().map(|w| w.matched_by),
        Some(WorkloadMatch::Owner)
    );
    assert_eq!(current.status, Status::Succeeded);
    assert_eq!(current.at_ms, rfc3339_to_epoch_ms("2026-11-30T10:00:00Z"));
    assert_eq!(
        current.images,
        ["ghcr.io/acme/api:sha-3a3b3c3", "envoyproxy/envoy:v1.31"],
        "containers first, then init containers"
    );
    assert!(
        current
            .change_cause
            .as_deref()
            .is_some_and(|c| c.starts_with("kubectl set image"))
    );
    assert_eq!(
        current.revision, None,
        "a ReplicaSet states no commit; the fold reads the tag"
    );
}

#[test]
fn replica_counts_say_how_far_a_rollout_got_and_no_further() {
    let read = read(EXPORT, "prod").unwrap();
    assert_eq!(
        find(&read, "shop/Deployment/api", 2).status,
        Status::Unknown
    );
    assert_eq!(
        find(&read, "shop/Rollout/web", 9).status,
        Status::InProgress
    );
    assert_eq!(
        find(&read, "shop/StatefulSet/db", 4).status,
        Status::Unknown
    );
}

#[test]
fn an_argo_rollout_and_a_controller_revision_read_like_a_deployment() {
    let read = read(EXPORT, "prod").unwrap();
    let web = find(&read, "shop/Rollout/web", 9);
    assert_eq!(web.key(), "deploy/k8s/prod/shop/Rollout/web/9-66f7");
    assert_eq!(web.images, ["ghcr.io/acme/web:git-9e9f9a9"]);

    let db = find(&read, "shop/StatefulSet/db", 4);
    assert_eq!(db.key(), "deploy/k8s/prod/shop/StatefulSet/db/4-6b8d4f");
    assert_eq!(db.images, ["postgres:17"]);
}

#[test]
fn what_records_no_rollout_is_counted_not_guessed_at() {
    let read = read(EXPORT, "prod").unwrap();
    assert_eq!(read.items, 6);
    assert_eq!(read.events.len(), 4);
    assert_eq!(read.other_kinds, 1, "the Pod");
    assert_eq!(read.no_owner, 1, "the ReplicaSet nothing owns");
}

#[test]
fn a_single_object_reads_as_well_as_a_list_and_noise_is_refused() {
    let one = r#"{"kind": "ReplicaSet", "metadata": {"name": "api-abc", "namespace": "shop",
        "ownerReferences": [{"kind": "Deployment", "name": "api"}]}}"#;
    let read = read(one, "staging").unwrap();
    assert_eq!(read.events.len(), 1);
    let only = &read.events[0];
    assert_eq!(only.key(), "deploy/k8s/staging/shop/Deployment/api/_-abc");
    assert_eq!(
        only.sequence, None,
        "no revision annotation: the fold leaves it unchained"
    );

    let err = super::read("not json", "prod").unwrap_err();
    assert!(format!("{err:#}").contains("kubectl get"), "{err:#}");
}

#[test]
fn an_export_folds_into_a_rollout_chain_with_its_commits() {
    let read = read(EXPORT, "prod").unwrap();
    let declared = Declared {
        workloads: ["shop/Deployment/api".to_string()].into_iter().collect(),
        ..Declared::default()
    };
    let folded = fold(&read.events, &declared);

    let supersedes: Vec<(&str, &str)> = folded
        .edges
        .iter()
        .filter(|e| e.ty == "SUPERSEDES")
        .map(|e| (e.src.as_str(), e.dst.as_str()))
        .collect();
    assert_eq!(
        supersedes,
        [(
            "deploy/k8s/prod/shop/Deployment/api/3-7d9f8c6b5",
            "deploy/k8s/prod/shop/Deployment/api/2-5c4b3a291"
        )]
    );
    let r = &folded.report;
    assert_eq!(
        (r.by_tag, r.no_revision),
        (3, 1),
        "postgres:17 names no commit"
    );
    assert_eq!((r.deployed, r.undeclared), (2, 2));
}
