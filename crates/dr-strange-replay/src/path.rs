//! A run's path rebuilt from the plane: from its task along that run's own
//! `NEXT` edges, since a shared node has one outgoing edge per run through it.

use ahash::AHashMap;
use dr_strange_core::{Dir, EdgeId, NodeId, NodeRecord, PlaneHandle, PropValue};

use crate::error::Result;
use crate::fold::{NEXT, OF};
use crate::wire::Params;

/// One run's path: the task, the environment, then every message.
pub(crate) struct Path {
    /// The run's key.
    pub run: String,
    /// The nodes in order, the task first.
    pub nodes: Vec<NodeId>,
    /// The run's edge into each node after the first, in order.
    pub hops: Vec<EdgeId>,
}

/// Whether `run`, whose path is `path`, was served any recorded answer: its
/// own `served` mark, else, for a run recorded before runs were marked, any of
/// its answers'.
pub(crate) fn replayed(plane: &PlaneHandle<'_>, run: &NodeRecord, path: &Path) -> Result<bool> {
    match crate::runs::text(run, "served").as_str() {
        "replay" => return Ok(true),
        "live" => return Ok(false),
        _ => {}
    }
    for hop in &path.hops {
        if let Some(edge) = plane.edge(*hop)?
            && matches!(edge.properties.get("served").map(|p| &p.value), Some(PropValue::Str(s)) if s == "replay")
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The request parameters each answer on `path` was recorded under, where they were kept.
pub(crate) fn params(plane: &PlaneHandle<'_>, path: &Path) -> Result<Vec<Params>> {
    let mut out = Vec::new();
    for hop in &path.hops {
        if let Some(edge) = plane.edge(*hop)?
            && let Some(PropValue::Str(json)) = edge.properties.get("params").map(|p| &p.value)
            && let Some(kept) = Params::from_json(json)
        {
            out.push(kept);
        }
    }
    Ok(out)
}

/// Rebuilds paths, reading each node's outgoing `NEXT` edges once.
pub(crate) struct Paths<'p, 'db> {
    plane: &'p PlaneHandle<'db>,
    next: AHashMap<NodeId, Vec<(String, NodeId, EdgeId)>>,
}

impl<'p, 'db> Paths<'p, 'db> {
    pub(crate) fn new(plane: &'p PlaneHandle<'db>) -> Self {
        Self {
            plane,
            next: AHashMap::new(),
        }
    }

    /// Every run of `task`, sorted by run key.
    pub(crate) fn of_task(&mut self, task: NodeId) -> Result<Vec<Path>> {
        let mut paths = Vec::new();
        for run in self.plane.neighbors(task, Dir::In, Some(OF))? {
            let Some(node) = self.plane.node(run.node)? else {
                continue;
            };
            paths.push(self.of_run(node.external_key.unwrap_or_default(), task)?);
        }
        paths.sort_by(|a, b| a.run.cmp(&b.run));
        Ok(paths)
    }

    /// The path of the run keyed `run` from its task.
    pub(crate) fn of_run(&mut self, run: String, task: NodeId) -> Result<Path> {
        let mut nodes = vec![task];
        let mut hops = Vec::new();
        let mut at = task;
        loop {
            if !self.next.contains_key(&at) {
                let mut out = Vec::new();
                for n in self.plane.neighbors(at, Dir::Out, Some(NEXT))? {
                    if let Some(edge) = self.plane.edge(n.edge)?
                        && let Some(PropValue::Str(r)) =
                            edge.properties.get("run").map(|p| &p.value)
                    {
                        out.push((r.clone(), n.node, n.edge));
                    }
                }
                self.next.insert(at, out);
            }
            match self.next[&at].iter().find(|(r, _, _)| *r == run) {
                Some((_, to, edge)) => {
                    at = *to;
                    nodes.push(at);
                    hops.push(*edge);
                }
                None => break,
            }
        }
        Ok(Path { run, nodes, hops })
    }
}

#[cfg(test)]
mod tests {
    use dr_strange_core::{Database, Dir};

    use super::*;
    use crate::claude_code;
    use crate::fold::{ENDS, Import, Mode, RunsPlane, Source, fold};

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

    fn task(plane: &PlaneHandle<'_>) -> NodeId {
        plane.query().scan_label("Task").nodes().unwrap()[0].id
    }

    #[test]
    fn a_run_is_replayed_by_its_own_mark_else_by_any_answer_served_from_the_recording() {
        let db = db();
        let plane = db.plane("fixture_runs").unwrap();
        let path = Paths::new(&plane).of_task(task(&plane)).unwrap().remove(0);
        let run = |plane: &PlaneHandle<'_>| plane.node_by_key(&path.run).unwrap().unwrap();
        let set = |id, key: &str, value: &str| {
            let mut txn = plane.write().unwrap();
            let value = dr_strange_core::PropDesc::new(PropValue::Str(value.into()));
            match id {
                Some(edge) => txn.set_edge_prop(edge, key, value).unwrap(),
                None => txn.set_prop(run(&plane).id, key, value).unwrap(),
            }
            txn.commit().unwrap();
        };
        assert!(
            !replayed(&plane, &run(&plane), &path).unwrap(),
            "imported, so live"
        );
        set(Some(path.hops[1]), "served", "replay");
        let plane = db.plane("fixture_runs").unwrap();
        assert!(
            replayed(&plane, &run(&plane), &path).unwrap(),
            "an unmarked run is read from its answers"
        );
        set(None, "served", "live");
        let plane = db.plane("fixture_runs").unwrap();
        assert!(
            !replayed(&plane, &run(&plane), &path).unwrap(),
            "its own mark wins"
        );
        set(None, "served", "replay");
        let plane = db.plane("fixture_runs").unwrap();
        assert!(replayed(&plane, &run(&plane), &path).unwrap());
    }

    #[test]
    fn every_run_of_a_task_is_rebuilt_sorted_and_ends_where_the_run_says() {
        let db = db();
        let plane = db.plane("fixture_runs").unwrap();
        let task = task(&plane);
        let paths = Paths::new(&plane).of_task(task).unwrap();
        assert_eq!(paths.len(), 3);
        assert!(paths.windows(2).all(|w| w[0].run < w[1].run));
        for path in &paths {
            assert_eq!(path.nodes[0], task);
            let run = plane.node_by_key(&path.run).unwrap().unwrap();
            let end = plane.neighbors(run.id, Dir::Out, Some(ENDS)).unwrap()[0].node;
            assert_eq!(path.nodes.last(), Some(&end), "{}", path.run);
            assert_eq!(path.hops.len() + 1, path.nodes.len());
            for (hop, to) in path.hops.iter().zip(&path.nodes[1..]) {
                assert_eq!(plane.edge(*hop).unwrap().unwrap().dst, *to);
            }
        }
    }

    #[test]
    fn runs_share_their_common_prefix_and_part_after_it() {
        let db = db();
        let plane = db.plane("fixture_runs").unwrap();
        let paths = Paths::new(&plane).of_task(task(&plane)).unwrap();
        let shared = |a: &Path, b: &Path| {
            a.nodes
                .iter()
                .zip(&b.nodes)
                .take_while(|(x, y)| x == y)
                .count()
        };
        for (i, a) in paths.iter().enumerate() {
            for b in &paths[i + 1..] {
                let n = shared(a, b);
                assert!(n >= 1, "every run starts at the task");
                assert!(
                    n < a.nodes.len().min(b.nodes.len()),
                    "two runs never coincide"
                );
            }
        }
    }

    #[test]
    fn a_run_the_plane_does_not_hold_is_its_task_alone() {
        let db = db();
        let plane = db.plane("fixture_runs").unwrap();
        let task = task(&plane);
        let path = Paths::new(&plane).of_run("run:none".into(), task).unwrap();
        assert_eq!(path.nodes, [task]);
    }
}
