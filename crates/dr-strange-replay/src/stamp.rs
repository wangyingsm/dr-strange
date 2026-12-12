//! Runs made on uncommitted code, given the commit their code became.
//!
//! [`settle`] does it unasked, and only exactly: a run whose `tree` a commit
//! has ran that commit's code, so it gains that `rev`. [`stamp`] does it by
//! hand for the rest — a partial commit, edits made after the run, a tree too
//! large to read — and marks the run `rev_by: hand`, since its code was not
//! that commit's.

use ahash::AHashMap;
use dr_strange_core::{
    Database, Error as StoreError, NodeRecord, PlaneHandle, PropDesc, PropValue,
};
use std::path::Path;

use crate::error::Result;
use crate::fold::{Mode, RUN, RunsPlane};
use crate::live::run_name;
use crate::rev::git;
use crate::runs::text;

/// What `rev_by` reads on a run stamped by hand.
pub const BY_HAND: &str = "hand";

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

/// What a stamp by hand came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stamped {
    /// The commit stamped.
    pub rev: String,
    /// The runs stamped, by name.
    pub runs: Vec<String>,
    /// Names, and `tree` prefixes, that matched no run.
    pub unknown: Vec<String>,
    /// Whether anything was written.
    pub applied: bool,
}

impl Stamped {
    /// A short report.
    pub fn render(&self, plane: &RunsPlane) -> String {
        let mut out = String::new();
        if !self.runs.is_empty() {
            let verb = if self.applied {
                "stamped"
            } else {
                "would stamp"
            };
            out.push_str(&format!(
                "{verb} {} run(s) in `{}` @ {} by hand: their code was not exactly that commit's\n",
                self.runs.len(),
                plane.as_str(),
                &self.rev[..self.rev.len().min(12)]
            ));
            for run in &self.runs {
                out.push_str(&format!("  {run}\n"));
            }
            if !self.applied {
                out.push_str("dry run: pass --apply to stamp them\n");
            }
        }
        for name in &self.unknown {
            out.push_str(&format!("no run named `{name}`, nor one with that tree\n"));
        }
        out
    }
}

/// Stamps the runs `names` names — by name, key, or `tree:<prefix>` — with
/// `rev`, a commit already resolved.
pub fn stamp(
    db: &Database,
    plane: &RunsPlane,
    names: &[String],
    rev: &str,
    mode: Mode,
) -> Result<Stamped> {
    let mut stamped = Stamped {
        rev: rev.to_string(),
        ..Stamped::default()
    };
    let Some(handle) = open(db, plane)? else {
        stamped.unknown = names.to_vec();
        return Ok(stamped);
    };
    let all = handle.query().scan_label(RUN[0]).nodes()?;
    let mut ids = Vec::new();
    for name in names {
        let matched: Vec<&NodeRecord> = all.iter().filter(|run| names_run(run, name)).collect();
        if matched.is_empty() {
            stamped.unknown.push(name.clone());
        }
        for run in matched {
            if !ids.contains(&run.id) {
                ids.push(run.id);
                stamped
                    .runs
                    .push(run_name(run.external_key.as_deref().unwrap_or_default()));
            }
        }
    }
    if mode == Mode::Apply && !ids.is_empty() {
        let mut txn = handle.write()?;
        for id in ids {
            txn.set_prop(id, "rev", PropDesc::new(PropValue::Str(rev.to_string())))?;
            txn.set_prop(id, "rev_by", PropDesc::new(PropValue::Str(BY_HAND.into())))?;
        }
        txn.commit()?;
        stamped.applied = true;
    }
    Ok(stamped)
}

/// Whether `name` names `run`: its key, its name, or `tree:` and a prefix of its tree.
fn names_run(run: &NodeRecord, name: &str) -> bool {
    let key = run.external_key.as_deref().unwrap_or_default();
    match name.strip_prefix("tree:") {
        Some(prefix) => !prefix.is_empty() && text(run, "tree").starts_with(prefix),
        None => key == name || run_name(key) == name,
    }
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

    #[test]
    fn a_stamp_by_hand_names_runs_or_a_tree_and_is_marked() {
        let dir = repo();
        let root = dir.path();
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("repo");
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        run_now(&db, "a", root);
        run_now(&db, "b", root);
        let tree = prop(&db, "a", "tree");
        let names = [format!("tree:{}", &tree[..8]), "a".into(), "nope".into()];
        let preview = stamp(&db, &plane, &names, "cafe", Mode::Preview).unwrap();
        assert_eq!((preview.runs.len(), preview.applied), (2, false));
        assert_eq!(preview.unknown, vec!["nope".to_string()]);
        assert!(
            preview.render(&plane).contains("dry run"),
            "{}",
            preview.render(&plane)
        );
        assert_eq!(prop(&db, "a", "rev"), "");
        let done = stamp(&db, &plane, &names, "cafe", Mode::Apply).unwrap();
        assert!(done.applied && done.render(&plane).contains("stamped 2 run(s)"));
        assert_eq!(
            (prop(&db, "b", "rev"), prop(&db, "b", "rev_by")),
            ("cafe".into(), BY_HAND.into())
        );
        let none = stamp(
            &db,
            &RunsPlane::of("other"),
            &["a".into()],
            "cafe",
            Mode::Apply,
        )
        .unwrap();
        assert_eq!(none.unknown, vec!["a".to_string()]);
        assert!(
            !names_run(&none_run(), "tree:"),
            "an empty prefix names nothing"
        );
    }

    fn none_run() -> NodeRecord {
        let db = Database::in_memory().unwrap();
        let handle = db.create_plane("x", Properties::new()).unwrap();
        let mut txn = handle.write().unwrap();
        txn.create_node_with_key("run:proxy:x", RUN, Properties::new())
            .unwrap();
        txn.commit().unwrap();
        handle.query().scan_label("Run").nodes().unwrap().remove(0)
    }
}
