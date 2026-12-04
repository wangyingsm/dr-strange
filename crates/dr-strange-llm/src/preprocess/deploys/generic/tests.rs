use super::*;

/// Two rollouts of one VM service, as a pipeline would write them.
const RECORDS: &str = r#"[
  {"id": 41, "workload": "vm/billing", "environment": "prod", "commit": "9f2c1b7",
   "status": "success", "at": "2026-12-04T10:00:00Z"},
  {"id": "42", "workload": "vm/billing", "environment": "prod", "commit": "a1b2c3d",
   "status": "running", "images": ["ghcr.io/acme/billing:sha-a1b2c3d"], "cause": "hotfix"}
]"#;

#[test]
fn a_record_states_its_workload_environment_commit_and_order() {
    let events = read(RECORDS).unwrap();
    assert_eq!(events.len(), 2);
    let first = &events[0];
    assert_eq!(first.key(), "deploy/generic/prod/vm/billing/41");
    assert_eq!(first.chain(), "generic/prod/vm/billing");
    assert_eq!(
        first.workload,
        Some(WorkloadRef {
            key: "vm/billing".into(),
            matched_by: WorkloadMatch::Reported,
        })
    );
    assert_eq!(first.revision.as_deref(), Some("9f2c1b7"));
    assert_eq!(first.status, Status::Succeeded);
    assert_eq!(first.sequence, Some(41));
    assert_eq!(first.at_ms, Some(1_796_378_400_000));

    let second = &events[1];
    assert_eq!(
        second.sequence,
        Some(42),
        "a numeric id written as text orders too"
    );
    assert_eq!(second.status, Status::InProgress);
    assert_eq!(second.images, ["ghcr.io/acme/billing:sha-a1b2c3d"]);
    assert_eq!(second.change_cause.as_deref(), Some("hotfix"));
}

#[test]
fn one_object_and_one_per_line_read_as_a_list() {
    let line =
        |id: &str| format!(r#"{{"id": "{id}", "workload": "vm/billing", "environment": "prod"}}"#);
    assert_eq!(read(&line("7")).unwrap().len(), 1);
    let lines = format!("{}\n{}\n", line("7"), line("8"));
    let events = read(&lines).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].status, Status::Unknown, "no status is unknown");
}

#[test]
fn an_id_that_is_not_a_number_orders_only_by_its_sequence() {
    let text = r#"[{"id": "rel-2026-12", "workload": "w", "environment": "e"},
                   {"id": "rel-2027-01", "workload": "w", "environment": "e", "sequence": 9}]"#;
    let events = read(text).unwrap();
    assert_eq!(events[0].sequence, None);
    assert_eq!(events[1].sequence, Some(9));
}

#[test]
fn a_mistake_is_refused_with_where_it_is() {
    let err = |text: &str| format!("{:#}", read(text).unwrap_err());
    let typo = err(r#"{"id": 1, "workload": "w", "environment": "e", "comit": "9f2c1b7"}"#);
    assert!(
        typo.contains("comit") && typo.contains("record 1"),
        "{typo}"
    );
    let missing =
        err(r#"[{"id": 1, "workload": "w", "environment": "e"}, {"id": 2, "workload": "w"}]"#);
    assert!(
        missing.contains("environment") && missing.contains("record 2"),
        "{missing}"
    );
    let status = err(r#"{"id": 1, "workload": "w", "environment": "e", "status": "ok"}"#);
    assert!(status.contains("unknown status `ok`"), "{status}");
    let at = err(r#"{"id": 1, "workload": "w", "environment": "e", "at": "yesterday"}"#);
    assert!(at.contains("RFC 3339"), "{at}");
    let empty = err(r#"{"id": 1, "workload": " ", "environment": "e"}"#);
    assert!(empty.contains("`workload` is empty"), "{empty}");
    assert!(err("[]").contains("no rollout record"));
    assert!(err("not json").contains("not a generic rollout record"));
    assert!(err("17").contains("expected a rollout record"));
}
