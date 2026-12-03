use super::*;

/// Two pages of `glab api --paginate projects/acme%2Fshop/deployments`, trimmed.
const PAGES: &str = r#"[
  {"id": 41, "iid": 1, "ref": "main", "sha": "99d03678b90d914dbb1b109132516d71a4a03ea8",
   "created_at": "2026-11-30T10:00:00.000Z", "updated_at": "2026-11-30T10:05:00.000Z",
   "status": "success", "user": {"username": "ada"},
   "environment": {"id": 9, "name": "production", "external_url": "https://shop.example"},
   "deployable": {"id": 7, "status": "success", "pipeline": {"id": 36}}}
]
[
  {"id": 42, "iid": 2, "ref": "main", "sha": "a91957a858320c0e17f3a0eca7cfacbff50ea29a",
   "created_at": "2026-12-01T10:00:00.000Z", "status": "canceled",
   "environment": {"id": 9, "name": "production"}},
  {"id": 43, "iid": 3, "ref": "main", "sha": "b91957a858320c0e17f3a0eca7cfacbff50ea29b",
   "created_at": "2026-12-02T10:00:00.000Z", "status": "blocked",
   "environment": {"id": 10, "name": "staging"}}
]"#;

#[test]
fn a_deployment_is_keyed_by_the_project_it_was_read_for_and_its_iid() {
    let events = read(PAGES, "acme/shop").unwrap();
    assert_eq!(events.len(), 3, "both pages are read");

    let first = &events[0];
    assert_eq!(first.key(), "deploy/gitlab/acme/shop/1");
    assert_eq!(first.chain(), "gitlab/production");
    assert_eq!(first.sequence, Some(1));
    assert_eq!(
        first.revision.as_deref(),
        Some("99d03678b90d914dbb1b109132516d71a4a03ea8")
    );
    assert_eq!(first.at_ms, rfc3339_to_epoch_ms("2026-11-30T10:00:00.000Z"));
    assert_eq!(first.workload, None);
    assert_eq!(events[2].chain(), "gitlab/staging");
}

#[test]
fn every_documented_status_maps_and_an_unheard_one_is_unknown() {
    for (raw, want) in [
        ("success", Status::Succeeded),
        ("failed", Status::Failed),
        ("created", Status::InProgress),
        ("running", Status::InProgress),
        ("blocked", Status::InProgress),
        ("canceled", Status::Canceled),
        ("skipped", Status::Canceled),
        ("something-new", Status::Unknown),
    ] {
        assert_eq!(status(Some(raw)), want, "{raw}");
    }
    assert_eq!(status(None), Status::Unknown);
    let events = read(PAGES, "acme/shop").unwrap();
    assert_eq!(events[1].status, Status::Canceled);
}

#[test]
fn a_project_path_is_required_and_trimmed_and_noise_is_refused() {
    assert_eq!(
        read(PAGES, "/acme/shop/").unwrap()[0].key(),
        "deploy/gitlab/acme/shop/1"
    );
    let err = read(PAGES, "").unwrap_err();
    assert!(
        format!("{err:#}").contains("does not name its project"),
        "{err:#}"
    );
    let err = read("{\"message\": \"404 Project Not Found\"}", "acme/shop").unwrap_err();
    assert!(format!("{err:#}").contains("glab api"), "{err:#}");
}
