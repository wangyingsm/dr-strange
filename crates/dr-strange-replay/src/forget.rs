//! Forgetting runs: a run's own edges and its `Run` node go, and so does every
//! node on its path that no run kept reaches. A node another run passes
//! through, or a task another run is of, stays: the tree it shares is theirs.

use ahash::AHashSet;
use dr_strange_core::{Database, Dir, EdgeId, Error as StoreError, NodeId, PlaneHandle};

use crate::error::Result;
use crate::fold::{Mode, NEXT, OF, RUN, RunsPlane};
use crate::live::run_name;
use crate::path::Paths;

/// What forgetting came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forgotten {
    /// The runs forgotten, by name.
    pub runs: Vec<String>,
    /// Their hops, removed.
    pub hops: usize,
    /// The nodes no kept run reaches, removed.
    pub nodes: usize,
    /// The nodes their paths share with kept runs, left in place.
    pub shared: usize,
    /// Names that matched no run.
    pub unknown: Vec<String>,
    /// Whether anything was written.
    pub applied: bool,
}

impl Forgotten {
    /// A short report.
    pub fn render(&self, plane: &RunsPlane) -> String {
        let mut out = String::new();
        if !self.runs.is_empty() {
            let verb = if self.applied {
                "forgot"
            } else {
                "would forget"
            };
            out.push_str(&format!(
                "{verb} {} run(s) in `{}`: {} hop(s), {} node(s) no other run reaches; \
                 {} shared node(s) kept\n",
                self.runs.len(),
                plane.as_str(),
                self.hops,
                self.nodes,
                self.shared
            ));
            for run in &self.runs {
                out.push_str(&format!("  {run}\n"));
            }
            if !self.applied {
                out.push_str("dry run: pass --apply to forget them\n");
            }
        }
        for name in &self.unknown {
            out.push_str(&format!("no run named `{name}`\n"));
        }
        out
    }
}

/// Forgets the runs `names` names, by name or key.
pub fn forget(db: &Database, plane: &RunsPlane, names: &[String], mode: Mode) -> Result<Forgotten> {
    let handle = match db.plane(plane.as_str()) {
        Ok(handle) => handle,
        Err(StoreError::NotFound(_)) => {
            return Ok(Forgotten {
                unknown: names.to_vec(),
                ..Forgotten::default()
            });
        }
        Err(e) => return Err(e.into()),
    };
    let mut forgotten = Forgotten::default();
    let mut runs: Vec<(NodeId, String)> = Vec::new();
    let all = handle.query().scan_label(RUN[0]).nodes()?;
    for name in names {
        let matched: Vec<_> = all
            .iter()
            .filter_map(|n| Some((n.id, n.external_key.clone()?)))
            .filter(|(_, key)| key == name || run_name(key) == *name)
            .collect();
        if matched.is_empty() {
            forgotten.unknown.push(name.clone());
        }
        for found in matched {
            if !runs.contains(&found) {
                runs.push(found);
            }
        }
    }
    let gone_runs: AHashSet<NodeId> = runs.iter().map(|(id, _)| *id).collect();
    let mut hops: AHashSet<EdgeId> = AHashSet::new();
    let mut path_nodes: Vec<NodeId> = Vec::new();
    let mut paths = Paths::new(&handle);
    for (run, key) in &runs {
        for task in handle.neighbors(*run, Dir::Out, Some(OF))? {
            let path = paths.of_run(key.clone(), task.node)?;
            hops.extend(path.hops);
            for node in path.nodes {
                if !path_nodes.contains(&node) {
                    path_nodes.push(node);
                }
            }
        }
        forgotten.runs.push(run_name(key));
    }
    let mut doomed = Vec::new();
    for node in path_nodes {
        if kept(&handle, node, &hops, &gone_runs)? {
            forgotten.shared += 1;
        } else {
            doomed.push(node);
        }
    }
    forgotten.hops = hops.len();
    forgotten.nodes = doomed.len();
    if mode == Mode::Apply && !runs.is_empty() {
        let mut txn = handle.write()?;
        for edge in &hops {
            txn.delete_edge(*edge)?;
        }
        for (run, _) in &runs {
            txn.delete_node(*run)?;
        }
        for node in &doomed {
            txn.delete_node(*node)?;
        }
        txn.commit()?;
        forgotten.applied = true;
    }
    Ok(forgotten)
}

/// Whether a kept run still reaches `node`: a `NEXT` edge not being removed,
/// or a run not being removed that is of it.
fn kept(
    handle: &PlaneHandle<'_>,
    node: NodeId,
    hops: &AHashSet<EdgeId>,
    gone_runs: &AHashSet<NodeId>,
) -> Result<bool> {
    let other_hop = handle
        .neighbors(node, Dir::Both, Some(NEXT))?
        .iter()
        .any(|n| !hops.contains(&n.edge));
    let other_run = handle
        .neighbors(node, Dir::In, Some(OF))?
        .iter()
        .any(|n| !gone_runs.contains(&n.node));
    Ok(other_hop || other_run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_code;
    use crate::fold::{Import, Source, fold};
    use crate::runs::runs;

    /// The fixture's three runs of one task, folded into a fresh database.
    fn db() -> Database {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
        let export = claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap();
        let db = Database::in_memory().unwrap();
        let import = Import::plain(Source::CLAUDE_CODE, &export);
        fold(&db, &RunsPlane::of("fixture"), &import, Mode::Apply).unwrap();
        db
    }

    fn run_keys(db: &Database) -> Vec<String> {
        let plane = db.plane("fixture_runs").unwrap();
        let mut keys: Vec<String> = plane
            .query()
            .scan_label("Run")
            .nodes()
            .unwrap()
            .into_iter()
            .filter_map(|n| n.external_key)
            .collect();
        keys.sort();
        keys
    }

    /// The plane's node and edge counts.
    fn counts(db: &Database) -> (u64, u64) {
        let counters = db.plane("fixture_runs").unwrap().counters().unwrap();
        (counters.nodes, counters.edges)
    }

    #[test]
    fn a_forgotten_run_takes_only_what_no_other_run_reaches() {
        let db = db();
        let p = RunsPlane::of("fixture");
        let keys = run_keys(&db);
        assert_eq!(keys.len(), 3);
        let before = counts(&db);
        let preview = forget(&db, &p, &keys[..1], Mode::Preview).unwrap();
        assert!(!preview.applied);
        assert_eq!(counts(&db), before, "a dry run writes nothing");
        assert!(preview.shared > 0, "the task and opening are shared");
        assert!(preview.render(&p).contains("--apply"));

        let done = forget(&db, &p, &keys[..1], Mode::Apply).unwrap();
        assert_eq!(
            (done.hops, done.nodes, done.shared),
            (preview.hops, preview.nodes, preview.shared)
        );
        assert_eq!(run_keys(&db), keys[1..]);
        let (nodes, _) = counts(&db);
        assert_eq!(nodes, before.0 - done.nodes as u64 - 1);
        let listed = runs(&db.plane("fixture_runs").unwrap(), &Default::default()).unwrap();
        assert!(listed.contains("2 run(s)"), "{listed}");
    }

    #[test]
    fn forgetting_every_run_empties_the_plane_and_unknown_names_are_reported() {
        let db = db();
        let p = RunsPlane::of("fixture");
        let mut names = run_keys(&db);
        names.push("nope".into());
        let done = forget(&db, &p, &names, Mode::Apply).unwrap();
        assert_eq!(done.runs.len(), 3);
        assert_eq!(done.shared, 0, "nothing is kept once every run goes");
        assert_eq!(done.unknown, ["nope"]);
        assert_eq!(counts(&db), (0, 0));
        assert!(done.render(&p).contains("no run named `nope`"));
        let none = forget(&db, &RunsPlane::of("absent"), &names[..1], Mode::Apply).unwrap();
        assert_eq!(none.unknown.len(), 1);
    }
}
