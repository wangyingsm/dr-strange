use super::*;

/// The GraphQL answer's shape, as `gh api graphql` returns it for a Pages site.
const GRAPHQL: &str = r#"{"data": {"repository": {
  "nameWithOwner": "acme/shop",
  "deployments": {"nodes": [
    {"databaseId": 101, "commitOid": "8a9796d8a0df26236f2dba5a3247afb2d34b4d55",
     "environment": "production", "createdAt": "2026-11-24T20:10:58Z", "description": null,
     "state": "INACTIVE",
     "statuses": {"nodes": [{"state": "INACTIVE"}, {"state": "SUCCESS"}, {"state": "IN_PROGRESS"}]}},
    {"databaseId": 102, "commitOid": "c89b898c288e42dbd2a4c6250807b3b2b7044c3c",
     "environment": "production", "createdAt": "2026-12-03T07:09:41Z", "description": "hotfix",
     "state": "FAILURE",
     "statuses": {"nodes": [{"state": "FAILURE"}, {"state": "IN_PROGRESS"}]}},
    {"databaseId": 103, "commitOid": "d00d00d00d00d00d00d00d00d00d00d00d00d00d",
     "environment": "staging", "createdAt": "2026-12-03T08:00:00Z", "description": "",
     "state": "QUEUED", "statuses": {"nodes": []}}
  ]}
}}}"#;

/// `gh api repos/acme/shop/deployments`, trimmed.
const REST: &str = r#"[
  {"id": 102, "url": "https://api.github.com/repos/acme/shop/deployments/102",
   "sha": "c89b898c288e42dbd2a4c6250807b3b2b7044c3c", "environment": "production",
   "created_at": "2026-12-03T07:09:41Z", "description": null, "task": "deploy"}
]"#;

fn by_id(read: &Read, id: &str) -> Event {
    read.events
        .iter()
        .find(|e| e.id.as_str() == id)
        .cloned()
        .unwrap_or_else(|| panic!("no event {id}"))
}

#[test]
fn a_graphql_deployment_states_its_commit_environment_and_order() {
    let read = read(GRAPHQL).unwrap();
    assert!(read.with_status);
    assert_eq!(read.events.len(), 3);

    let first = by_id(&read, "acme/shop/101");
    assert_eq!(first.key(), "deploy/github/acme/shop/101");
    assert_eq!(first.chain(), "github/production");
    assert_eq!(first.source, Source::GitHub);
    assert_eq!(
        first.sequence,
        Some(101),
        "a deployment's id is GitHub's own order"
    );
    assert_eq!(
        first.revision.as_deref(),
        Some("8a9796d8a0df26236f2dba5a3247afb2d34b4d55")
    );
    assert_eq!(first.at_ms, rfc3339_to_epoch_ms("2026-11-24T20:10:58Z"));
    assert_eq!(first.workload, None, "a deployment names no workload");
    assert!(first.images.is_empty());
}

#[test]
fn one_success_outranks_the_inactive_a_newer_deployment_leaves_behind() {
    let read = read(GRAPHQL).unwrap();
    assert_eq!(by_id(&read, "acme/shop/101").status, Status::Succeeded);
    assert_eq!(by_id(&read, "acme/shop/102").status, Status::Failed);
    assert_eq!(by_id(&read, "acme/shop/103").status, Status::InProgress);
    assert_eq!(status(&["INACTIVE", "ABANDONED"]), Status::Unknown);
    assert_eq!(status(&["ACTIVE"]), Status::Succeeded);
}

#[test]
fn a_description_is_kept_as_the_reason_and_an_empty_one_is_not() {
    let read = read(GRAPHQL).unwrap();
    assert_eq!(
        by_id(&read, "acme/shop/102").change_cause.as_deref(),
        Some("hotfix")
    );
    assert_eq!(by_id(&read, "acme/shop/103").change_cause, None);
}

#[test]
fn the_rest_list_reads_the_same_event_and_says_it_carries_no_status() {
    let rest = read(REST).unwrap();
    assert!(!rest.with_status);
    let event = by_id(&rest, "acme/shop/102");
    assert_eq!(event.status, Status::Unknown);

    let graphql = by_id(&read(GRAPHQL).unwrap(), "acme/shop/102");
    assert_eq!(
        event.key(),
        graphql.key(),
        "both shapes key one deployment alike"
    );
    assert_eq!(event.revision, graphql.revision);
    assert_eq!(event.sequence, graphql.sequence);
}

#[test]
fn an_answer_with_no_repository_or_no_json_is_refused_with_the_reason() {
    let missing = r#"{"data": {"repository": null}}"#;
    let err = read(missing).unwrap_err();
    assert!(
        format!("{err:#}").contains("names no repository"),
        "{err:#}"
    );

    let err = read("[{\"id\": 1, \"url\": \"https://example.com/elsewhere\"}]").unwrap_err();
    assert!(
        format!("{err:#}").contains("no repository in its url"),
        "{err:#}"
    );

    let err = read("<html>").unwrap_err();
    assert!(format!("{err:#}").contains("gh api"), "{err:#}");
}

#[test]
fn the_documented_query_asks_for_every_field_the_reader_takes() {
    for field in [
        "nameWithOwner",
        "databaseId",
        "commitOid",
        "environment",
        "createdAt",
        "description",
        "state",
        "statuses",
    ] {
        assert!(QUERY.contains(field), "{field}");
    }
}

#[test]
fn paginated_rest_pages_read_as_one_list_and_empty_input_is_refused() {
    let second = r#"[{"id": 101, "url": "https://api.github.com/repos/acme/shop/deployments/101",
        "sha": "8a9796d8a0df26236f2dba5a3247afb2d34b4d55", "environment": "production"}]"#;
    let paged = read(&format!("{REST}\n{second}")).unwrap();
    assert!(!paged.with_status);
    let ids: Vec<&str> = paged.events.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["acme/shop/102", "acme/shop/101"]);

    let err = read("  \n").unwrap_err();
    assert!(format!("{err:#}").contains("input is empty"), "{err:#}");
}
