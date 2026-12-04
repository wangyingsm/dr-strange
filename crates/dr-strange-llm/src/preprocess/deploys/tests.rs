use dr_strange_core::Database;

use super::*;

const API: &str = "prod/Deployment/api";

/// A ReplicaSet-shaped event of `API` at revision `seq`, running `image`.
fn rs(seq: i64, image: &str) -> Event {
    Event {
        source: Source::Kubernetes,
        id: EventId::new(format!("prod/prod/api/{seq}-h{seq}")),
        environment: Some("prod".into()),
        workload: Some(WorkloadRef {
            key: API.into(),
            matched_by: WorkloadMatch::Owner,
        }),
        sequence: Some(seq),
        at_ms: Some(1_700_000_000_000 + seq * 1000),
        status: Status::Succeeded,
        images: vec![image.into()],
        revision: None,
        config_revision: None,
        change_cause: None,
    }
}

/// A GitHub-deployment-shaped event: an environment and a sha, no workload.
fn gh(id: i64, sha: &str) -> Event {
    Event {
        source: Source::GitHub,
        id: EventId::new(format!("acme/api/{id}")),
        environment: Some("production".into()),
        workload: None,
        sequence: Some(id),
        at_ms: None,
        status: Status::Unknown,
        images: Vec::new(),
        revision: Some(sha.into()),
        config_revision: None,
        change_cause: None,
    }
}

/// What the manifests declare: `API` running a tagged image.
fn declaring_api() -> Declared {
    Declared {
        workloads: [API.to_string()].into_iter().collect(),
        images: ["ghcr.io/acme/api:sha-1a1b1c1".to_string()]
            .into_iter()
            .collect(),
        prior: AHashMap::new(),
    }
}

fn prop(props: &Properties, name: &str) -> Option<String> {
    match props.get(name).map(|d| &d.value) {
        Some(PropValue::Str(s)) => Some(s.clone()),
        Some(PropValue::Int(n)) => Some(n.to_string()),
        None => None,
        other => panic!("{name} is {other:?}"),
    }
}

fn node<'a>(folded: &'a Folded, key: &str) -> &'a DigestNode {
    folded
        .nodes
        .iter()
        .find(|n| n.key == key)
        .unwrap_or_else(|| panic!("no node {key}"))
}

fn edges<'a>(folded: &'a Folded, ty: &str) -> Vec<(&'a str, &'a str)> {
    let mut out: Vec<_> = folded
        .edges
        .iter()
        .filter(|e| e.ty == ty)
        .map(|e| (e.src.as_str(), e.dst.as_str()))
        .collect();
    out.sort_unstable();
    out
}

#[test]
fn an_event_is_keyed_by_its_source_and_chained_by_its_workload_or_environment() {
    let k8s = rs(3, "x:latest");
    assert_eq!(k8s.key(), "deploy/k8s/prod/prod/api/3-h3");
    assert_eq!(k8s.chain(), "k8s/prod/prod/Deployment/api");
    let forge = gh(41, "abc1234");
    assert_eq!(forge.key(), "deploy/github/acme/api/41");
    assert_eq!(forge.chain(), "github/production");
    let bare = Event {
        environment: None,
        ..gh(1, "abc1234")
    };
    assert_eq!(bare.chain(), "github");
}

#[test]
fn the_source_s_revision_outranks_the_tag_and_a_floating_tag_yields_none() {
    let stated = Event {
        revision: Some(" ABCDEF0 ".into()),
        ..rs(1, "ghcr.io/acme/api:sha-1a1b1c1")
    };
    let tagged = rs(2, "ghcr.io/acme/api:sha-2a2b2c2");
    let floating = rs(3, "ghcr.io/acme/api:latest");
    let folded = fold(
        &[stated.clone(), tagged.clone(), floating.clone()],
        &declaring_api(),
    );

    let at = |e: &Event, p: &str| prop(&node(&folded, &e.key()).props, p);
    assert_eq!(at(&stated, "revision").as_deref(), Some("abcdef0"));
    assert_eq!(at(&stated, "matched_by").as_deref(), Some("source"));
    assert_eq!(at(&tagged, "revision").as_deref(), Some("2a2b2c2"));
    assert_eq!(at(&tagged, "matched_by").as_deref(), Some("tag"));
    assert_eq!(at(&floating, "revision"), None);
    assert_eq!(at(&floating, "matched_by"), None);
    let r = &folded.report;
    assert_eq!((r.by_source, r.by_tag, r.no_revision), (1, 1, 1));
}

#[test]
fn deployed_is_drawn_only_onto_a_declared_workload() {
    let elsewhere = Event {
        workload: Some(WorkloadRef {
            key: "prod/Deployment/other".into(),
            matched_by: WorkloadMatch::Stated,
        }),
        ..rs(1, "x:latest")
    };
    let folded = fold(&[rs(2, "x:latest"), elsewhere.clone()], &declaring_api());

    assert_eq!(edges(&folded, DEPLOYED), [(rs(2, "").key().as_str(), API)]);
    let deployed = folded.edges.iter().find(|e| e.ty == DEPLOYED).unwrap();
    assert_eq!(
        prop(&deployed.props, "matched_by").as_deref(),
        Some("owner")
    );
    assert_eq!(
        prop(&node(&folded, &elsewhere.key()).props, "workload").as_deref(),
        Some("prod/Deployment/other"),
        "the name is kept even where no edge is drawn"
    );
    assert_eq!((folded.report.deployed, folded.report.undeclared), (1, 1));
}

/// Only a workload the record itself reports is minted; one the import was told is not.
#[test]
fn a_reported_workload_nothing_declares_is_minted_once_and_deployed_onto() {
    let named = |seq: i64, matched_by: WorkloadMatch| Event {
        source: Source::Generic,
        id: EventId::new(format!("prod/vm/billing/{seq}")),
        workload: Some(WorkloadRef {
            key: "vm/billing".into(),
            matched_by,
        }),
        ..gh(seq, "9f2c1b7")
    };
    let folded = fold(
        &[
            named(1, WorkloadMatch::Reported),
            named(2, WorkloadMatch::Reported),
        ],
        &Declared::default(),
    );
    let workload = node(&folded, "vm/billing");
    assert_eq!(workload.label, WORKLOAD);
    assert_eq!(prop(&workload.props, "origin").as_deref(), Some("reported"));
    assert_eq!(
        folded.nodes.iter().filter(|n| n.label == WORKLOAD).count(),
        1,
        "two rollouts of it mint it once"
    );
    assert_eq!(edges(&folded, DEPLOYED).len(), 2);
    let r = &folded.report;
    assert_eq!((r.workloads_minted, r.deployed, r.undeclared), (1, 2, 0));

    let told = fold(&[named(1, WorkloadMatch::Stated)], &Declared::default());
    assert!(
        told.nodes.iter().all(|n| n.label != WORKLOAD),
        "a told workload is never minted"
    );
    assert_eq!(
        (told.report.workloads_minted, told.report.undeclared),
        (0, 1)
    );
}

#[test]
fn an_undeclared_image_is_minted_once_with_the_manifest_readers_properties() {
    let declared = "ghcr.io/acme/api:sha-1a1b1c1";
    let fresh = "ghcr.io/acme/api:sha-2a2b2c2";
    let folded = fold(
        &[rs(1, declared), rs(2, fresh), rs(3, fresh)],
        &declaring_api(),
    );

    let images: Vec<&str> = folded
        .nodes
        .iter()
        .filter(|n| n.label == IMAGE)
        .map(|n| n.key.as_str())
        .collect();
    assert_eq!(images, [fresh], "a declared image is not rewritten");
    let image = &node(&folded, fresh).props;
    for (name, want) in [
        ("reference", fresh),
        ("registry", "ghcr.io"),
        ("repository", "acme/api"),
        ("tag", "sha-2a2b2c2"),
        ("revision", "2a2b2c2"),
        ("_generated_by", "deploys"),
    ] {
        assert_eq!(prop(image, name).as_deref(), Some(want), "{name}");
    }
    assert_eq!(edges(&folded, USES_IMAGE).len(), 3);
    assert_eq!(folded.report.images_minted, 1);
}

#[test]
fn rollouts_chain_newest_to_oldest_within_one_workload_or_environment() {
    let folded = fold(
        &[
            rs(3, "x:latest"),
            rs(1, "x:latest"),
            rs(2, "x:latest"),
            gh(7, "a1b2c3d"),
            gh(9, "b1b2c3d"),
        ],
        &declaring_api(),
    );
    let key = |e: Event| e.key();
    let mut want = vec![
        (key(rs(2, "")), key(rs(1, ""))),
        (key(rs(3, "")), key(rs(2, ""))),
        (key(gh(9, "")), key(gh(7, ""))),
    ];
    want.sort_unstable();
    let got: Vec<(String, String)> = edges(&folded, SUPERSEDES)
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    assert_eq!(got, want);
    assert_eq!(folded.report.superseded, 3);
}

#[test]
fn a_later_import_continues_the_chain_an_earlier_one_wrote() {
    let mut declared = declaring_api();
    declared.prior.insert(
        rs(1, "").chain(),
        vec![(1, rs(1, "").key()), (2, rs(2, "").key())],
    );
    let folded = fold(&[rs(2, "x:latest"), rs(3, "x:latest")], &declared);

    let got = edges(&folded, SUPERSEDES);
    let (k1, k2, k3) = (rs(1, "").key(), rs(2, "").key(), rs(3, "").key());
    assert_eq!(
        got,
        [(k2.as_str(), k1.as_str()), (k3.as_str(), k2.as_str())],
        "a re-imported event redraws its own edge, and the new one joins the newest"
    );
    assert_eq!(folded.report.out_of_order, 0);
}

#[test]
fn an_event_older_than_what_an_earlier_import_chained_is_left_out_of_the_chain() {
    let mut declared = declaring_api();
    declared.prior.insert(
        rs(1, "").chain(),
        vec![(1, rs(1, "").key()), (5, rs(5, "").key())],
    );
    let folded = fold(&[rs(3, "x:latest")], &declared);

    assert!(edges(&folded, SUPERSEDES).is_empty());
    assert_eq!(folded.report.out_of_order, 1);
}

#[test]
fn an_event_with_no_sequence_or_a_shared_one_is_counted_and_not_chained() {
    let unordered = Event {
        sequence: None,
        ..rs(4, "x:latest")
    };
    let twin = Event {
        id: EventId::new("prod/prod/api/2-other"),
        ..rs(2, "x:latest")
    };
    let folded = fold(&[rs(2, "x:latest"), twin, unordered], &declaring_api());

    assert!(edges(&folded, SUPERSEDES).is_empty());
    assert_eq!(folded.report.unordered, 3);
}

#[test]
fn folding_the_same_export_twice_writes_the_same_facts() {
    let batch = [rs(1, "ghcr.io/acme/api:sha-2a2b2c2"), rs(2, "x:latest")];
    let once = fold(&batch, &declaring_api());
    let twice = fold(
        &[batch[1].clone(), batch[0].clone(), batch[0].clone()],
        &declaring_api(),
    );

    let keys = |f: &Folded| f.nodes.iter().map(|n| n.key.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&once), keys(&twice));
    assert_eq!(edges(&once, SUPERSEDES), edges(&twice, SUPERSEDES));
    assert_eq!(once.report, twice.report);
}

#[test]
fn declared_reads_workloads_images_and_earlier_events_from_the_plane() {
    assert!(declared(None).unwrap().workloads.is_empty());

    let db = Database::in_memory().unwrap();
    db.create_plane("code_ops", Properties::new()).unwrap();
    let plane = db.plane("code_ops").unwrap();
    {
        let mut txn = plane.write().unwrap();
        txn.create_node_with_key(API, &[WORKLOAD], Properties::new())
            .unwrap();
        txn.create_node_with_key("x:latest", &[IMAGE], Properties::new())
            .unwrap();
        for node in fold(&[rs(4, "x:latest")], &Declared::default()).nodes {
            if node.label == DEPLOY_EVENT {
                txn.create_node_with_key(&node.key, &[DEPLOY_EVENT], node.props)
                    .unwrap();
            }
        }
        let unchained = Properties::new();
        txn.create_node_with_key("deploy/github/x/1", &[DEPLOY_EVENT], unchained)
            .unwrap();
        txn.commit().unwrap();
    }

    let d = declared(Some(&plane)).unwrap();
    assert!(d.workloads.contains(API));
    assert!(d.images.contains("x:latest"));
    assert_eq!(
        d.prior.get(&rs(4, "").chain()),
        Some(&vec![(4, rs(4, "").key())])
    );
    assert_eq!(
        d.prior.len(),
        1,
        "an event with no chain or sequence is not a link"
    );
}

#[test]
fn a_sidecar_without_a_revision_leaves_the_tag_rule_to_the_app_image() {
    let app = "ghcr.io/acme/api:sha-3a3b3c3";
    let with_sidecar = Event {
        images: vec![app.into(), "envoyproxy/envoy:v1.31".into()],
        ..rs(1, "")
    };
    let folded = fold(std::slice::from_ref(&with_sidecar), &declaring_api());

    let props = &node(&folded, &with_sidecar.key()).props;
    assert_eq!(prop(props, "revision").as_deref(), Some("3a3b3c3"));
    assert_eq!(prop(props, "matched_by").as_deref(), Some("tag"));
    assert_eq!(
        edges(&folded, USES_IMAGE).len(),
        2,
        "one edge per container's image"
    );
}

#[test]
fn two_images_naming_different_revisions_yield_none_and_say_so() {
    let split = Event {
        images: vec![
            "ghcr.io/acme/api:sha-3a3b3c3".into(),
            "ghcr.io/acme/worker:sha-4a4b4c4".into(),
        ],
        ..rs(1, "")
    };
    let folded = fold(std::slice::from_ref(&split), &declaring_api());

    assert_eq!(prop(&node(&folded, &split.key()).props, "revision"), None);
    let r = &folded.report;
    assert_eq!((r.no_revision, r.ambiguous_tag), (1, 1));
}

#[test]
fn one_workload_in_two_environments_is_two_chains() {
    let staging = |seq| Event {
        id: EventId::new(format!("staging/prod/api/{seq}-s{seq}")),
        environment: Some("staging".into()),
        ..rs(seq, "x:latest")
    };
    let folded = fold(
        &[rs(1, "x:latest"), rs(4, "x:latest"), staging(2), staging(3)],
        &declaring_api(),
    );

    let got = edges(&folded, SUPERSEDES);
    let (p1, p4, s2, s3) = (
        rs(1, "").key(),
        rs(4, "").key(),
        staging(2).key(),
        staging(3).key(),
    );
    let mut want = vec![(p4.as_str(), p1.as_str()), (s3.as_str(), s2.as_str())];
    want.sort_unstable();
    assert_eq!(
        got, want,
        "prod's revision 4 follows prod's 1, not staging's 3"
    );
}

fn status(s: Status) -> Properties {
    let mut p = Properties::new();
    p.insert(
        STATUS.into(),
        PropDesc::new(PropValue::Str(s.as_str().into())),
    );
    p
}

#[test]
fn a_later_import_s_status_replaces_the_held_one_unless_it_is_unknown() {
    let held = status(Status::InProgress);
    let done = merge_event(&held, &status(Status::Succeeded));
    assert_eq!(prop(&done, STATUS).as_deref(), Some("succeeded"));
    let silent = merge_event(&status(Status::Succeeded), &status(Status::Unknown));
    assert_eq!(prop(&silent, STATUS).as_deref(), Some("succeeded"));
}

#[test]
fn a_recorded_rollout_takes_what_the_source_changed_and_is_not_written_again() {
    let db = Database::in_memory().unwrap();
    db.create_plane("code_ops", Properties::new()).unwrap();
    let plane = db.plane("code_ops").unwrap();
    let image = "ghcr.io/acme/api:sha-1a1b1c1";
    let mut started = rs(1, image);
    started.status = Status::InProgress;
    let key = started.key();
    let first = fold(&[started], &declaring_api());
    let written = crate::digest::DigestResult {
        nodes: first.nodes,
        edges: first.edges,
        ..Default::default()
    };
    let mut txn = plane.write().unwrap();
    txn.create_node_with_key(API, &["Workload"], Properties::new())
        .unwrap();
    txn.create_node_with_key(image, &["Image"], Properties::new())
        .unwrap();
    written.apply(&plane, &mut txn).unwrap();
    txn.commit().unwrap();
    assert!(
        plane.node_by_key(&key).unwrap().is_some(),
        "{key} was not written"
    );

    let mut nodes = fold(&[rs(1, image)], &declaring_api()).nodes;
    assert_eq!(update_recorded(&mut nodes, &plane).unwrap(), (1, 1));
    assert!(
        nodes.iter().all(|n| n.key != key),
        "a held rollout is not handed to the writer"
    );
    let held = plane.node_by_key(&key).unwrap().unwrap();
    assert_eq!(prop(&held.properties, STATUS).as_deref(), Some("succeeded"));

    let mut again = fold(&[rs(1, image)], &declaring_api()).nodes;
    assert_eq!(update_recorded(&mut again, &plane).unwrap(), (1, 0));
}
