use dr_strange_core::Database;

use super::*;

/// Two rollouts of `shop/Deployment/api`, as `kubectl get rs -o json` lists them.
const EXPORT: &str = r#"{"kind": "List", "items": [
  {"kind": "ReplicaSet",
   "metadata": {"name": "api-b", "namespace": "shop",
     "annotations": {"deployment.kubernetes.io/revision": "2"},
     "labels": {"pod-template-hash": "b"},
     "ownerReferences": [{"kind": "Deployment", "name": "api", "controller": true}]},
   "spec": {"replicas": 1, "template": {"spec": {"containers": [{"image": "ghcr.io/acme/api:sha-2a2b2c2"}]}}},
   "status": {"readyReplicas": 1}},
  {"kind": "ReplicaSet",
   "metadata": {"name": "api-a", "namespace": "shop",
     "annotations": {"deployment.kubernetes.io/revision": "1"},
     "labels": {"pod-template-hash": "a"},
     "ownerReferences": [{"kind": "Deployment", "name": "api", "controller": true}]},
   "spec": {"replicas": 0, "template": {"spec": {"containers": [{"image": "ghcr.io/acme/api:sha-1a1b1c1"}]}}}}
]}"#;

fn k8s(environment: Option<&str>) -> Import {
    Import {
        format: Format::Kubernetes,
        environment: environment.map(str::to_string),
        project: None,
        workload: None,
    }
}

/// A database holding the code plane `code` and nothing beside it.
fn code_only() -> Database {
    let db = Database::in_memory().unwrap();
    db.create_plane("code", Properties::new()).unwrap();
    db
}

/// An ops plane beside `code` declaring the workload the export rolls out.
fn declaring_api() -> Database {
    let db = code_only();
    db.create_plane("code_ops", Properties::new()).unwrap();
    let plane = db.plane("code_ops").unwrap();
    let mut txn = plane.write().unwrap();
    txn.create_node_with_key("shop/Deployment/api", &["Workload"], Properties::new())
        .unwrap();
    txn.commit().unwrap();
    db
}

fn refusal(db: &Database, what: &Import, text: &str) -> String {
    format!("{:#}", import(db, "code", what, text, false).unwrap_err())
}

#[test]
fn an_import_asks_for_what_its_record_does_not_say() {
    let db = declaring_api();
    assert!(refusal(&db, &k8s(None), EXPORT).contains("give the environment"));
    let told = Import {
        workload: Some("shop/Deployment/api".into()),
        ..k8s(Some("prod"))
    };
    assert!(refusal(&db, &told, EXPORT).contains("names its own workload"));
    let gitlab = Import {
        format: Format::GitLab,
        ..k8s(None)
    };
    assert!(refusal(&db, &gitlab, "[]").contains("give the project"));
    let generic = Import {
        format: Format::Generic,
        ..k8s(Some("prod"))
    };
    assert!(refusal(&db, &generic, "[]").contains("names its own environment"));
}

#[test]
fn a_code_plane_the_database_lacks_is_refused_and_nothing_is_created() {
    let db = Database::in_memory().unwrap();
    let message = format!(
        "{:#}",
        import(&db, "code", &k8s(Some("prod")), EXPORT, true).unwrap_err()
    );
    assert!(message.contains("code"), "{message}");
    assert!(
        db.plane("code_ops").is_err(),
        "a stray ops plane was created"
    );
}

#[test]
fn a_format_is_named_on_the_wire_as_the_cli_names_it() {
    for (format, name) in [
        (Format::Kubernetes, "\"k8s\""),
        (Format::GitHub, "\"github\""),
        (Format::GitLab, "\"gitlab\""),
    ] {
        assert_eq!(serde_json::to_string(&format).unwrap(), name);
        assert_eq!(serde_json::from_str::<Format>(name).unwrap(), format);
    }
}

#[test]
fn a_dry_run_writes_nothing_and_an_import_twice_writes_once() {
    let db = declaring_api();
    let what = k8s(Some("prod"));

    let dry = import(&db, "code", &what, EXPORT, false).unwrap();
    assert_eq!(dry.written, None);
    assert_eq!((dry.read.events, dry.read.objects), (2, Some(2)));
    assert!(
        dry.render().contains("dry run — pass --apply"),
        "{}",
        dry.render()
    );
    let ops = db.plane("code_ops").unwrap();
    assert!(
        ops.query()
            .scan_label("DeployEvent")
            .nodes()
            .unwrap()
            .is_empty()
    );

    let first = import(&db, "code", &what, EXPORT, true).unwrap();
    let written = first.written.clone().unwrap();
    assert_eq!((written.nodes, written.edges), (4, 5));
    assert!(
        first.render().contains("ops: wrote 4 node(s), 5 edge(s)"),
        "{}",
        first.render()
    );

    let again = import(&db, "code", &what, EXPORT, true).unwrap();
    assert_eq!(
        again.written,
        Some(Written {
            edges_recorded: 5,
            rollouts_recorded: 2,
            ..Written::default()
        })
    );
    assert!(
        again.render().contains("ops: no new node or edge"),
        "{}",
        again.render()
    );
}

#[test]
fn an_import_into_a_tree_with_no_ops_plane_creates_one() {
    let db = code_only();
    let rest = r#"[{"id": 7, "url": "https://api.github.com/repos/acme/shop/deployments/7",
        "sha": "c89b898c288e42dbd2a4c6250807b3b2b7044c3c", "environment": "production"}]"#;
    let what = Import {
        format: Format::GitHub,
        environment: None,
        project: None,
        workload: None,
    };
    let done = import(&db, "code", &what, rest, true).unwrap();
    assert_eq!(done.plane, "code_ops");
    assert_eq!(done.read.with_status, Some(false));
    assert!(
        done.render().contains("the REST list carries no status"),
        "{}",
        done.render()
    );
    assert_eq!(done.written.unwrap().nodes, 1);
    assert!(db.plane("code_ops").is_ok());
}

#[test]
fn a_generic_record_mints_the_workload_it_reports_and_deployed_reaches_it() {
    let db = code_only();
    let record = r#"{"id": 7, "workload": "vm/billing", "environment": "prod",
        "commit": "9f2c1b7", "status": "succeeded"}"#;
    let what = Import {
        format: Format::Generic,
        environment: None,
        project: None,
        workload: None,
    };

    let first = import(&db, "code", &what, record, true).unwrap();
    assert!(
        first
            .render()
            .contains("1 workload(s) no manifest declares, minted"),
        "{}",
        first.render()
    );
    let ops = db.plane("code_ops").unwrap();
    let workload = ops.node_by_key("vm/billing").unwrap().expect("minted");
    let deployed = ops
        .neighbors(workload.id, dr_strange_core::Dir::In, Some("DEPLOYED"))
        .unwrap();
    assert_eq!(deployed.len(), 1, "the rollout is DEPLOYED onto it");

    let again = import(&db, "code", &what, record, true).unwrap();
    assert_eq!(again.folded.workloads_minted, 0, "{}", again.render());
    assert!(
        again.render().contains("ops: no new node or edge"),
        "{}",
        again.render()
    );
}
