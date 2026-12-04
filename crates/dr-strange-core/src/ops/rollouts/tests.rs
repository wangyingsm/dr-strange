use super::*;
use crate::api::Database;
use crate::ops::deployed;
use crate::types::{PropDesc, Properties};

/// `c1 ← c2 ← c3 ← c4` on main, and `h1` a hotfix off `c2`.
const C1: &str = "c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1";
const C2: &str = "c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2";
const C3: &str = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
const C4: &str = "c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4";
const H1: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const API: &str = "prod/Deployment/api";
const PROD: &str = "k8s/prod/prod/Deployment/api";
const STAGING: &str = "k8s/staging/prod/Deployment/api";

fn props(pairs: Vec<(&str, PropValue)>) -> Properties {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), PropDesc::new(v)))
        .collect()
}

fn s(v: &str) -> PropValue {
    PropValue::Str(v.into())
}

fn history(db: &Database) {
    let plane = db.create_plane("acme_git", Properties::new()).unwrap();
    let mut txn = plane.write().unwrap();
    let mut id = std::collections::HashMap::new();
    for (sha, ts, summary) in [
        (C1, 1000, "first"),
        (C2, 2000, "second"),
        (C3, 3000, "third"),
        (C4, 4000, "fourth"),
        (H1, 2500, "hotfix"),
    ] {
        let node = props(vec![
            ("sha", s(sha)),
            ("summary", s(summary)),
            ("author_name", s("Ada")),
            ("committed_at", s("2026-11-01T10:00:00+00:00")),
            ("committed_ts", PropValue::Int(ts)),
        ]);
        id.insert(
            sha,
            txn.create_node_with_key(&format!("commit:{sha}"), &["Commit"], node)
                .unwrap(),
        );
    }
    for (child, parent) in [(C2, C1), (C3, C2), (C4, C3), (H1, C2)] {
        let edge = props(vec![("order", PropValue::Int(1))]);
        txn.create_edge(id[child], id[parent], "PARENT", edge)
            .unwrap();
    }
    txn.commit().unwrap();
}

/// Prod: #1 c1, #2 c3, #3 c2 (a rollback), #4 h1, #5 c4 (diverged), #6 c4 (a restart).
/// Staging: #1 with no revision, #2 with one no commit holds.
fn rollouts_plane(db: &Database) {
    let plane = db.create_plane("acme_ops", Properties::new()).unwrap();
    let mut txn = plane.write().unwrap();
    let workload = txn
        .create_node_with_key(API, &["Workload"], props(vec![("kind", s("Deployment"))]))
        .unwrap();
    let prod = [C1, C3, C2, H1, C4, C4].map(Some);
    let staging = [None, Some("e0e0e0e")];
    for (chain, revisions) in [(PROD, &prod[..]), (STAGING, &staging[..])] {
        let mut before = None;
        for (i, revision) in revisions.iter().enumerate() {
            let seq = i as i64 + 1;
            let mut p = props(vec![
                ("chain", s(chain)),
                ("status", s("succeeded")),
                ("sequence", PropValue::Int(seq)),
                ("at", s(&format!("2026-12-0{seq}T10:00:00Z"))),
            ]);
            if let Some(r) = revision {
                p.insert("revision".into(), PropDesc::new(s(r)));
            }
            let key = format!("deploy/{chain}/{seq}");
            let id = txn.create_node_with_key(&key, &["DeployEvent"], p).unwrap();
            txn.create_edge(id, workload, "DEPLOYED", Properties::new())
                .unwrap();
            if let Some(prev) = before {
                txn.create_edge(id, prev, "SUPERSEDES", Properties::new())
                    .unwrap();
            }
            before = Some(id);
        }
    }
    txn.commit().unwrap();
}

fn fixture() -> Database {
    let db = Database::in_memory().unwrap();
    history(&db);
    rollouts_plane(&db);
    db
}

fn read(db: &Database, with_history: bool) -> Vec<Rollout> {
    let ops = db.plane("acme_ops").unwrap();
    let history = db.plane("acme_git").unwrap();
    let workload = ops.node_by_key(API).unwrap().unwrap();
    rollouts(&ops, with_history.then_some(&history), &workload).unwrap()
}

fn shas(commits: &[CommitRef]) -> Vec<&str> {
    commits.iter().map(|c| c.sha.as_str()).collect()
}

fn range(r: &Rollout) -> &Between {
    match &r.shipped {
        Shipped::Range { between, .. } => between,
        other => panic!("{} shipped {other:?}", r.label()),
    }
}

#[test]
fn rollouts_are_grouped_by_chain_and_newest_first() {
    let got: Vec<(String, String)> = read(&fixture(), true)
        .iter()
        .map(|r| (r.chain.clone(), r.label()))
        .collect();
    let want: Vec<(String, String)> = [
        (PROD, "#6"),
        (PROD, "#5"),
        (PROD, "#4"),
        (PROD, "#3"),
        (PROD, "#2"),
        (PROD, "#1"),
        (STAGING, "#2"),
        (STAGING, "#1"),
    ]
    .iter()
    .map(|(c, l)| (c.to_string(), l.to_string()))
    .collect();
    assert_eq!(got, want);
}

#[test]
fn each_rollout_ships_the_range_from_the_one_it_superseded() {
    let r = read(&fixture(), true);
    let (n6, n5, n4, n3, n2, n1) = (&r[0], &r[1], &r[2], &r[3], &r[4], &r[5]);

    assert_eq!(range(n2).direction(), Direction::Forward);
    assert_eq!(shas(&range(n2).ahead), [C3, C2], "newest first");

    assert_eq!(range(n3).direction(), Direction::Rollback);
    assert_eq!(shas(&range(n3).behind), [C3]);

    assert_eq!(shas(&range(n4).ahead), [H1]);

    assert_eq!(range(n5).direction(), Direction::Diverged);
    assert_eq!(shas(&range(n5).ahead), [C4, C3]);
    assert_eq!(shas(&range(n5).behind), [H1]);

    assert_eq!(range(n6).direction(), Direction::Same);
    assert_eq!(n1.shipped, Shipped::First);
    assert!(
        matches!(&n1.revision, Some(Provenance::Commit(c)) if c.sha.as_str() == C1),
        "{:?}",
        n1.revision
    );
}

#[test]
fn a_side_with_no_single_commit_leaves_the_range_unstated_and_says_which() {
    let r = read(&fixture(), true);
    let (s2, s1) = (&r[6], &r[7]);
    assert_eq!(s1.revision, None);
    assert!(
        matches!(&s2.revision, Some(Provenance::Elsewhere { revision }) if revision == "e0e0e0e")
    );
    assert_eq!(
        s2.shipped,
        Shipped::Unstated(
            "what it shipped is unstated: this rollout names no single commit".into()
        )
    );
}

#[test]
fn with_no_history_plane_no_range_is_stated() {
    let r = read(&fixture(), false);
    assert!(matches!(r[1].revision, Some(Provenance::NoHistory { .. })));
    assert!(matches!(r[1].shipped, Shipped::Unstated(_)));
}

#[test]
fn a_workload_answer_lists_its_rollouts_and_what_each_shipped() {
    let db = fixture();
    let ops = db.plane("acme_ops").unwrap();
    let history = db.plane("acme_git").unwrap();
    let text = deployed(&ops, Some(&history), Some(API)).unwrap();
    for line in [
        "  rollouts, newest first:\n",
        &format!("    {PROD}\n"),
        "      #6  2026-12-06T10:00:00Z  succeeded  → c4c4c4c",
        "        the same commit as #5: a restart or a configuration change\n",
        "        diverged from #4: +2 commit(s) it did not have, and 1 of its own not carried
",
        "        rollback: 1 commit(s) of #2 undone\n",
        "        +2 commit(s) since #1\n",
        "          c3c3c3c3c3c3  2026-11-01  \"third\"  (Ada)\n",
        "        supersedes nothing this plane recorded, so what it shipped is unstated\n",
        "      note: the oldest rollout here is the oldest an import saw — the chain is a lower bound\n",
        "      #1  2026-12-01T10:00:00Z  succeeded  — no revision: neither the source nor a single \
         image tag named one\n",
    ] {
        assert!(text.contains(line), "missing {line:?} in:\n{text}");
    }
}

#[test]
fn a_workload_with_no_rollouts_says_nothing_of_them() {
    let db = fixture();
    let ops = db.plane("acme_ops").unwrap();
    let lone = {
        let mut txn = ops.write().unwrap();
        txn.create_node_with_key("prod/Deployment/web", &["Workload"], Properties::new())
            .unwrap();
        txn.commit().unwrap();
        ops.node_by_key("prod/Deployment/web").unwrap().unwrap()
    };
    assert!(rollouts(&ops, None, &lone).unwrap().is_empty());
    assert_eq!(render(&[]), "");
}

fn carried_of(db: &Database, sha: &str) -> CarriedBy {
    let ops = db.plane("acme_ops").unwrap();
    let history = db.plane("acme_git").unwrap();
    let commit = match crate::rev::resolve_rev(&history, None, sha).unwrap() {
        crate::rev::RevAnswer::One(c) => c,
        other => panic!("{other:?}"),
    };
    carried(&ops, &history, &commit).unwrap()
}

fn firsts(by: &CarriedBy) -> Vec<(&str, &str, Option<bool>)> {
    by.chains
        .iter()
        .map(|c| (c.chain.as_str(), c.first.label.as_str(), c.still))
        .collect()
}

#[test]
fn a_commit_is_first_carried_by_the_rollout_that_ran_it_or_a_descendant() {
    let db = fixture();
    assert_eq!(firsts(&carried_of(&db, C3)), [(PROD, "#2", Some(true))]);
    assert_eq!(
        firsts(&carried_of(&db, C2)),
        [(PROD, "#2", Some(true))],
        "#2 ran c3, which carries c2"
    );
    assert_eq!(
        firsts(&carried_of(&db, H1)),
        [(PROD, "#4", Some(false))],
        "the hotfix is not on the line #6 runs"
    );
    let by = carried_of(&db, C1);
    assert_eq!(by.rollouts, 8);
    assert!(!by.capped);
}

#[test]
fn a_failed_rollout_carries_nothing() {
    let db = fixture();
    let ops = db.plane("acme_ops").unwrap();
    let mut txn = ops.write().unwrap();
    for (seq, status) in [(1, "failed"), (2, "succeeded"), (3, "canceled")] {
        let p = props(vec![
            ("chain", s("github/production")),
            ("status", s(status)),
            ("sequence", PropValue::Int(seq)),
            ("revision", s(C4)),
        ]);
        txn.create_node_with_key(
            &format!("deploy/github/acme/api/{seq}"),
            &["DeployEvent"],
            p,
        )
        .unwrap();
    }
    txn.commit().unwrap();

    let by = carried_of(&db, C4);
    let forge = by
        .chains
        .iter()
        .find(|c| c.chain == "github/production")
        .unwrap();
    assert_eq!(
        (forge.first.label.as_str(), forge.newest.label.as_str()),
        ("#2", "#2")
    );
}

#[test]
fn a_commit_answer_says_where_it_was_rolled_out() {
    let db = fixture();
    let ops = db.plane("acme_ops").unwrap();
    let history = db.plane("acme_git").unwrap();
    let text = deployed(&ops, Some(&history), Some(H1)).unwrap();
    for line in [
        "  rolled out, first in each chain:\n",
        &format!("    {PROD}  #4  2026-12-04T10:00:00Z  succeeded, running a1a1a1a1a1a1\n"),
        "      not carried by the newest, #6: rolled back or diverged since\n",
    ] {
        assert!(text.contains(line), "missing {line:?} in:\n{text}");
    }
    let c4 = deployed(&ops, Some(&history), Some(C4)).unwrap();
    assert!(
        c4.contains("      still carried by the newest, #6\n"),
        "{c4}"
    );
}

#[test]
fn a_plane_with_no_rollouts_adds_nothing_and_one_with_rollouts_says_none_carried_it() {
    assert_eq!(
        render_carried(&CarriedBy {
            chains: Vec::new(),
            rollouts: 0,
            capped: false,
        }),
        ""
    );
    assert_eq!(
        render_carried(&CarriedBy {
            chains: Vec::new(),
            rollouts: 3,
            capped: true,
        }),
        "  rolled out by no rollout this plane recorded\n  note: the descendant walk stopped at \
         its cap, so a later rollout may carry it unseen\n"
    );
}

fn asked(db: &Database, key: &str) -> String {
    let ops = db.plane("acme_ops").unwrap();
    let history = db.plane("acme_git").unwrap();
    deployed(&ops, Some(&history), Some(key)).unwrap()
}

#[test]
fn a_rollout_asked_by_its_key_answers_as_that_rollout() {
    let db = fixture();
    let text = asked(&db, &format!("deploy/{PROD}/5"));
    for line in [
        &format!("DeployEvent deploy/{PROD}/5\n"),
        &format!("  rolled out {API}, in the chain {PROD}\n"),
        "  #5  2026-12-05T10:00:00Z  succeeded  → c4c4c4c4c4c4",
        "    diverged from #4: +2 commit(s) it did not have, and 1 of its own not carried\n",
        "      c3c3c3c3c3c3  2026-11-01  \"third\"  (Ada)\n",
        "  superseded by #6\n",
    ] {
        assert!(text.contains(line), "missing {line:?} in:\n{text}");
    }
    assert!(
        !text.contains("nothing this plane records says it runs an image"),
        "{text}"
    );
    assert!(
        asked(&db, &format!("deploy/{PROD}/6")).contains("the newest in its chain"),
        "{text}"
    );
}

#[test]
fn a_rollout_of_an_undeclared_workload_names_it_with_its_images_and_cause() {
    let db = fixture();
    let ops = db.plane("acme_ops").unwrap();
    let mut txn = ops.write().unwrap();
    let image = txn
        .create_node_with_key(
            "ghcr.io/acme/web:sha-c4c4c4c",
            &["Image"],
            Properties::new(),
        )
        .unwrap();
    let p = props(vec![
        ("chain", s("k8s/prod/prod/Deployment/web")),
        ("status", s("in_progress")),
        ("workload", s("prod/Deployment/web")),
        ("config_revision", s("9.1.0")),
        ("change_cause", s("kubectl set image")),
    ]);
    let event = txn
        .create_node_with_key("deploy/k8s/web/1", &["DeployEvent"], p)
        .unwrap();
    txn.create_edge(event, image, "USES_IMAGE", Properties::new())
        .unwrap();
    txn.commit().unwrap();

    let text = asked(&db, "deploy/k8s/web/1");
    for line in [
        "  rolled out prod/Deployment/web, which this plane does not declare, in the chain \
         k8s/prod/prod/Deployment/web\n",
        "  deploy/k8s/web/1  in_progress  — no revision",
        "  images: ghcr.io/acme/web:sha-c4c4c4c\n",
        "  configuration at 9.1.0, which is not the code's revision\n",
        "  cause: kubectl set image\n",
    ] {
        assert!(text.contains(line), "missing {line:?} in:\n{text}");
    }
}
