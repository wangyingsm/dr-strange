//! Runs made on uncommitted code, given the commit their code became.
//!
//! [`settle`] does it unasked, and only exactly: a run whose `tree` a commit
//! has ran that commit's code, so it gains that `rev`.

use ahash::AHashMap;
use dr_strange_core::{
    Database, Error as StoreError, NodeRecord, PlaneHandle, PropDesc, PropValue,
};
use std::path::Path;

use crate::error::Result;
use crate::fold::{RUN, RunsPlane};
use crate::live::run_name;
use crate::rev::git;
use crate::runs::text;

/// Each run settled, by name, with the commit it gained.
pub type Settled = Vec<(String, String)>;

/// Gives each run made on uncommitted code in `plane` the first commit, of
/// any ref in the repository at `root`, whose tree is the run's own.
pub fn settle(db: &Database, plane: &RunsPlane, root: &Path) -> Result<Settled> {
    let Some(handle) = open(db, plane)? else {
        return Ok(Vec::new());
    };
    let waiting: Vec<NodeRecord> = handle
        .query()
        .scan_label(RUN[0])
        .nodes()?
        .into_iter()
        .filter(|run| {
            text(run, "rev").is_empty()
                && text(run, "tree_partial").is_empty()
                && !text(run, "tree").is_empty()
                && !text(run, "base").is_empty()
        })
        .collect();
    let mut since: AHashMap<String, AHashMap<String, String>> = AHashMap::new();
    let mut settled = Vec::new();
    let mut found = Vec::new();
    for run in &waiting {
        let base = text(run, "base");
        let trees = since
            .entry(base.clone())
            .or_insert_with(|| commits_since(root, &base));
        if let Some(sha) = trees.get(&text(run, "tree")) {
            found.push((run.id, sha.clone()));
            settled.push((
                run_name(run.external_key.as_deref().unwrap_or_default()),
                sha.clone(),
            ));
        }
    }
    if !found.is_empty() {
        let mut txn = handle.write()?;
        for (id, sha) in found {
            txn.set_prop(id, "rev", PropDesc::new(PropValue::Str(sha)))?;
        }
        txn.commit()?;
    }
    Ok(settled)
}

/// Each tree a commit not reachable from `base` has, to the oldest such
/// commit; empty when git cannot say.
fn commits_since(root: &Path, base: &str) -> AHashMap<String, String> {
    let not_base = format!("^{base}");
    let args = [
        "log",
        "--all",
        &not_base,
        "--date-order",
        "--reverse",
        "--format=%H %T",
    ];
    let mut trees = AHashMap::new();
    for line in git(root, None, &args).unwrap_or_default().lines() {
        if let Some((sha, tree)) = line.split_once(' ') {
            trees
                .entry(tree.to_string())
                .or_insert_with(|| sha.to_string());
        }
    }
    trees
}

/// The runs plane, when there is one.
fn open<'a>(db: &'a Database, plane: &RunsPlane) -> Result<Option<PlaneHandle<'a>>> {
    match db.plane(plane.as_str()) {
        Ok(handle) => Ok(Some(handle)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use dr_strange_core::Properties;

    use super::*;
    use crate::rev::worktree;

    fn sh(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        sh(dir.path(), &["init", "-q"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        sh(dir.path(), &["add", "-A"]);
        sh(dir.path(), &["commit", "-q", "-m", "one"]);
        dir
    }

    /// A run in `repo_runs` stamped from the tree at `root` as it is now.
    fn run_now(db: &Database, name: &str, root: &Path) {
        let plane = RunsPlane::of("repo");
        let handle = match db.plane(plane.as_str()) {
            Ok(h) => h,
            Err(_) => db.create_plane(plane.as_str(), Properties::new()).unwrap(),
        };
        let mut props = Properties::new();
        for (key, value) in worktree(root).unwrap().entries() {
            props.insert(key.into(), PropDesc::new(PropValue::Str(value)));
        }
        let mut txn = handle.write().unwrap();
        txn.create_node_with_key(&format!("run:proxy:{name}"), RUN, props)
            .unwrap();
        txn.commit().unwrap();
    }

    fn prop(db: &Database, name: &str, key: &str) -> String {
        let handle = db.plane("repo_runs").unwrap();
        let runs = handle.query().scan_label("Run").nodes().unwrap();
        let run = runs
            .iter()
            .find(|r| r.external_key.as_deref() == Some(&format!("run:proxy:{name}")))
            .unwrap();
        text(run, key)
    }

    #[test]
    fn a_run_settles_on_the_commit_whose_tree_it_ran_and_no_other() {
        let dir = repo();
        let root = dir.path();
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("repo");
        assert!(
            settle(&db, &plane, root).unwrap().is_empty(),
            "no runs plane"
        );
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        run_now(&db, "whole", root);
        std::fs::write(root.join("b.txt"), "later\n").unwrap();
        run_now(&db, "more", root);
        assert!(
            settle(&db, &plane, root).unwrap().is_empty(),
            "nothing committed yet"
        );
        sh(root, &["add", "a.txt"]);
        sh(root, &["commit", "-q", "-m", "two"]);
        let two = sh(root, &["rev-parse", "HEAD"]);
        assert_eq!(
            settle(&db, &plane, root).unwrap(),
            vec![("whole".to_string(), two.clone())]
        );
        assert_eq!(prop(&db, "whole", "rev"), two);
        assert_eq!(
            prop(&db, "more", "rev"),
            "",
            "its tree has b.txt, the commit's does not"
        );
        assert!(
            settle(&db, &plane, root).unwrap().is_empty(),
            "a settled run is not settled again"
        );
    }

    #[test]
    fn an_amended_commit_settles_a_run_on_its_tree() {
        let dir = repo();
        let root = dir.path();
        let db = Database::in_memory().unwrap();
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        run_now(&db, "r", root);
        sh(root, &["commit", "-q", "--amend", "-am", "one, amended"]);
        let amended = sh(root, &["rev-parse", "HEAD"]);
        let settled = settle(&db, &RunsPlane::of("repo"), root).unwrap();
        assert_eq!(settled, vec![("r".to_string(), amended)]);
    }
}
