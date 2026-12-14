//! Runs made on uncommitted code, given the commit their code became.
//!
//! [`settle`] does it unasked, and only exactly: a run whose `tree` a commit
//! has ran that commit's code, so it gains that `rev`. [`stamp`] does it by
//! hand for the rest — a partial commit, edits made after the run, a tree too
//! large to read — and marks the run `rev_by: hand`, since its code was not
//! that commit's.
//!
//! [`stamp_params`] gives the answers of runs recorded before requests'
//! parameters were kept the values they were asked with, so a replay serves
//! them only to calls asking with the same.

use ahash::AHashMap;
use dr_strange_core::{
    Database, Error as StoreError, NodeRecord, PlaneHandle, PropDesc, PropValue,
};
use std::path::Path;

use serde_json::Value;

use crate::error::Result;
use crate::fold::{Mode, OF, RUN, RunsPlane};
use crate::live::run_name;
use crate::path::Paths;
use crate::rev::git;
use crate::runs::text;
use crate::wire::Params;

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
    let (runs, unknown) = named(&all, names);
    stamped.unknown = unknown;
    stamped.runs = runs.iter().map(|r| name_of(r)).collect();
    if mode == Mode::Apply && !runs.is_empty() {
        let mut txn = handle.write()?;
        for id in runs.iter().map(|r| r.id) {
            txn.set_prop(id, "rev", PropDesc::new(PropValue::Str(rev.to_string())))?;
            txn.set_prop(id, "rev_by", PropDesc::new(PropValue::Str(BY_HAND.into())))?;
        }
        txn.commit()?;
        stamped.applied = true;
    }
    Ok(stamped)
}

/// The parameters given to the answers of some runs, by hand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParamsStamped {
    /// The values given, as `path=value`.
    pub set: Vec<String>,
    /// The runs whose answers were given them, by name.
    pub runs: Vec<String>,
    /// How many answers that is.
    pub answers: usize,
    /// Names that matched no run.
    pub unknown: Vec<String>,
    /// Whether anything was written.
    pub applied: bool,
}

impl ParamsStamped {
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
                "{verb} `{}` on {} answer(s) of {} run(s) in `{}`: a replay serves them only to calls asking with it\n",
                self.set.join(", "),
                self.answers,
                self.runs.len(),
                plane.as_str(),
            ));
            for run in &self.runs {
                out.push_str(&format!("  {run}\n"));
            }
            if !self.applied {
                out.push_str("dry run: pass --apply to stamp them\n");
            }
        }
        for name in &self.unknown {
            out.push_str(&format!(
                "no run named `{name}`, nor one with that tree or prefix\n"
            ));
        }
        out
    }
}

/// Reads `path=value`: the value as JSON where it parses as JSON, else as a string.
pub fn parse_param(text: &str) -> std::result::Result<(String, Value), String> {
    match text.split_once('=') {
        Some((path, value)) if !path.is_empty() && path.split('.').all(|s| !s.is_empty()) => Ok((
            path.to_string(),
            serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.to_string())),
        )),
        _ => Err(format!(
            "`{text}` is not `path=value`, such as `thinking.type=disabled` or `reasoning_effort=low`"
        )),
    }
}

/// A stamp by hand: a commit, parameter values, or both, for the runs named.
#[derive(Debug, Clone, Default)]
pub struct ByHand {
    /// The runs: names, keys, `tree:<prefix>` or `prefix:<name>`.
    pub runs: Vec<String>,
    /// The commit, already resolved.
    pub rev: Option<String>,
    /// Each `path=value` to give their answers, as written.
    pub params: Vec<String>,
}

/// Applies `by_hand` and reports what it stamped, or would.
pub fn by_hand(db: &Database, plane: &RunsPlane, by_hand: &ByHand, mode: Mode) -> Result<String> {
    if by_hand.rev.is_none() && by_hand.params.is_empty() {
        return Err(crate::Error::Malformed {
            format: "stamp",
            what: "name a commit with `rev`, parameter values with `param`, or both".into(),
        });
    }
    let mut out = String::new();
    if let Some(rev) = &by_hand.rev {
        out.push_str(&stamp(db, plane, &by_hand.runs, rev, mode)?.render(plane));
    }
    if !by_hand.params.is_empty() {
        let set = by_hand
            .params
            .iter()
            .map(|p| parse_param(p))
            .collect::<std::result::Result<Vec<_>, String>>()
            .map_err(|what| crate::Error::Malformed {
                format: "stamp",
                what,
            })?;
        out.push_str(&stamp_params(db, plane, &by_hand.runs, &set, mode)?.render(plane));
    }
    Ok(out)
}

/// Gives every answer the runs `names` names recorded with a body to serve
/// the parameter values `set`, over whatever they were recorded with.
pub fn stamp_params(
    db: &Database,
    plane: &RunsPlane,
    names: &[String],
    set: &[(String, Value)],
    mode: Mode,
) -> Result<ParamsStamped> {
    let mut stamped = ParamsStamped {
        set: set
            .iter()
            .map(|(path, value)| format!("{path}={value}"))
            .collect(),
        ..ParamsStamped::default()
    };
    let Some(handle) = open(db, plane)? else {
        stamped.unknown = names.to_vec();
        return Ok(stamped);
    };
    let all = handle.query().scan_label(RUN[0]).nodes()?;
    let (runs, unknown) = named(&all, names);
    stamped.unknown = unknown;
    let mut paths = Paths::new(&handle);
    let mut writes = Vec::new();
    for run in runs {
        stamped.runs.push(name_of(run));
        let Some(task) = handle
            .neighbors(run.id, dr_strange_core::Dir::Out, Some(OF))?
            .first()
            .map(|n| n.node)
        else {
            continue;
        };
        let key = run.external_key.clone().unwrap_or_default();
        for hop in paths.of_run(key, task)?.hops {
            let Some(edge) = handle.edge(hop)? else {
                continue;
            };
            if !edge.properties.contains_key("raw") {
                continue;
            }
            let mut params = match edge.properties.get("params").map(|p| &p.value) {
                Some(PropValue::Str(json)) => Params::from_json(json).unwrap_or_default(),
                _ => Params::default(),
            };
            for (path, value) in set {
                params.set(path, value.clone());
            }
            writes.push((hop, params.to_json()));
        }
    }
    stamped.answers = writes.len();
    if mode == Mode::Apply {
        if !writes.is_empty() {
            let mut txn = handle.write()?;
            for (hop, params) in writes {
                txn.set_edge_prop(hop, "params", PropDesc::new(PropValue::Str(params)))?;
            }
            txn.commit()?;
        }
        stamped.applied = true;
    }
    Ok(stamped)
}

/// The runs of `all` that `names` name, each once in the order named, and the
/// names that named none.
fn named<'r>(all: &'r [NodeRecord], names: &[String]) -> (Vec<&'r NodeRecord>, Vec<String>) {
    let mut runs: Vec<&NodeRecord> = Vec::new();
    let mut unknown = Vec::new();
    for name in names {
        let matched: Vec<&NodeRecord> = all.iter().filter(|run| names_run(run, name)).collect();
        if matched.is_empty() {
            unknown.push(name.clone());
        }
        for run in matched {
            if !runs.iter().any(|r| r.id == run.id) {
                runs.push(run);
            }
        }
    }
    (runs, unknown)
}

fn name_of(run: &NodeRecord) -> String {
    run_name(run.external_key.as_deref().unwrap_or_default())
}

/// Whether `name` names `run`: its key, its name, `tree:` and a prefix of its
/// tree, or `prefix:` and the start of its name.
fn names_run(run: &NodeRecord, name: &str) -> bool {
    let key = run.external_key.as_deref().unwrap_or_default();
    if let Some(prefix) = name.strip_prefix("tree:") {
        return !prefix.is_empty() && text(run, "tree").starts_with(prefix);
    }
    if let Some(prefix) = name.strip_prefix("prefix:") {
        return !prefix.is_empty() && run_name(key).starts_with(prefix);
    }
    key == name || run_name(key) == name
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

    #[test]
    fn a_parameter_is_a_path_and_a_value_read_as_json_where_it_is_json() {
        assert_eq!(
            parse_param("thinking.type=disabled").unwrap(),
            (
                "thinking.type".to_string(),
                Value::String("disabled".into())
            )
        );
        assert_eq!(
            parse_param(r#"thinking={"type":"enabled"}"#).unwrap().1,
            serde_json::json!({"type": "enabled"})
        );
        assert_eq!(parse_param("n=2").unwrap().1, serde_json::json!(2));
        for bad in ["thinking", "=x", "a..b=1"] {
            assert!(
                parse_param(bad).unwrap_err().contains("not `path=value`"),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_prefix_names_every_run_whose_name_starts_with_it() {
        let run = none_run();
        assert!(names_run(&run, "prefix:x") && !names_run(&run, "prefix:y"));
        assert!(!names_run(&run, "prefix:"), "an empty prefix names nothing");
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
