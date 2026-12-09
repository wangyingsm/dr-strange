//! `diverge`: where one task's runs split, and what each branch said there.
//!
//! Each run's path is rebuilt from its own `NEXT` edges, then the paths are
//! walked together: steps every run shares are counted, and at the first step
//! where they differ each branch is named with the runs that took it and an
//! excerpt of what was said, then walked on its own. A split at the
//! environment names the tools whose definitions differ, since that is a
//! harness change rather than the model's.

use ahash::AHashMap;
use dr_strange_core::{Dir, NodeId, NodeRecord, PlaneHandle, PropValue};
use serde_json::Value;

use crate::error::Result;
use crate::fold::{NEXT, OF};
use crate::runs::{headline, text};

/// Runs named in a branch before the rest are only counted.
const RUNS_NAMED: usize = 3;
/// Characters of one block shown in an excerpt.
const BLOCK_CHARS: usize = 80;
/// Tasks listed when the one asked for is ambiguous.
const CANDIDATES: usize = 10;

/// One run's path: the task, the environment, then every message.
struct Path {
    run: String,
    nodes: Vec<NodeId>,
}

/// Where the runs of the task `task` names (its key, or text it contains) split.
pub fn diverge(plane: &PlaneHandle<'_>, task: &str) -> Result<String> {
    let name = plane.name()?;
    let task = match resolve(plane, task)? {
        Resolved::One(node) => node,
        Resolved::Many(nodes) => return Ok(candidates(&name, task, &nodes)),
        Resolved::None => {
            return Ok(format!(
                "`{name}`: no task matches `{task}`\nnext: `runs` lists every task with its key\n"
            ));
        }
    };
    let task_key = task.external_key.clone().unwrap_or_default();
    let paths = paths(plane, task.id)?;
    let mut out = format!(
        "`{name}` · {task_key} · {} run(s)\n  {}\n\n",
        paths.len(),
        headline(&text(&task, "text"))
    );
    if paths.len() < 2 {
        out.push_str("one run: nothing to diverge from\n");
    } else {
        let mut walk = Walk {
            plane,
            out: String::new(),
            nodes: AHashMap::new(),
        };
        walk.split(&paths.iter().collect::<Vec<_>>(), 0, 0)?;
        out.push_str(&walk.out);
    }
    out.push_str(&format!(
        "\nnext: `runs --task {task_key}` lists these runs with their tokens\n"
    ));
    Ok(out)
}

enum Resolved {
    One(NodeRecord),
    Many(Vec<NodeRecord>),
    None,
}

fn resolve(plane: &PlaneHandle<'_>, asked: &str) -> Result<Resolved> {
    if let Some(node) = plane.node_by_key(asked)? {
        return Ok(Resolved::One(node));
    }
    let mut found: Vec<NodeRecord> = plane
        .query()
        .scan_label("Task")
        .nodes()?
        .into_iter()
        .filter(|n| text(n, "text").contains(asked))
        .collect();
    Ok(match found.len() {
        0 => Resolved::None,
        1 => Resolved::One(found.remove(0)),
        _ => Resolved::Many(found),
    })
}

fn candidates(name: &str, asked: &str, nodes: &[NodeRecord]) -> String {
    let mut out = format!("`{name}`: {} tasks match `{asked}`\n", nodes.len());
    for node in nodes.iter().take(CANDIDATES) {
        out.push_str(&format!(
            "  {}  {}\n",
            node.external_key.as_deref().unwrap_or_default(),
            headline(&text(node, "text"))
        ));
    }
    if nodes.len() > CANDIDATES {
        out.push_str(&format!("  … {} more\n", nodes.len() - CANDIDATES));
    }
    out.push_str("next: `diverge` on one of these keys\n");
    out
}

/// Every run of `task`, each path followed along that run's own `NEXT` edges.
fn paths(plane: &PlaneHandle<'_>, task: NodeId) -> Result<Vec<Path>> {
    let mut next: AHashMap<NodeId, Vec<(String, NodeId)>> = AHashMap::new();
    let mut paths = Vec::new();
    for run in plane.neighbors(task, Dir::In, Some(OF))? {
        let Some(node) = plane.node(run.node)? else {
            continue;
        };
        let key = node.external_key.unwrap_or_default();
        let mut nodes = vec![task];
        let mut at = task;
        loop {
            if !next.contains_key(&at) {
                let mut hops = Vec::new();
                for n in plane.neighbors(at, Dir::Out, Some(NEXT))? {
                    if let Some(edge) = plane.edge(n.edge)?
                        && let Some(PropValue::Str(r)) =
                            edge.properties.get("run").map(|p| &p.value)
                    {
                        hops.push((r.clone(), n.node));
                    }
                }
                next.insert(at, hops);
            }
            match next[&at].iter().find(|(r, _)| *r == key) {
                Some((_, to)) => {
                    at = *to;
                    nodes.push(at);
                }
                None => break,
            }
        }
        paths.push(Path { run: key, nodes });
    }
    paths.sort_by(|a, b| a.run.cmp(&b.run));
    Ok(paths)
}

struct Walk<'p, 'db> {
    plane: &'p PlaneHandle<'db>,
    out: String,
    nodes: AHashMap<NodeId, NodeRecord>,
}

impl Walk<'_, '_> {
    /// Walks `group` on from position `from`, every run in it agreeing up to there.
    fn split(&mut self, group: &[&Path], from: usize, depth: usize) -> Result<()> {
        let pad = "  ".repeat(depth);
        let mut at = from;
        loop {
            let mut branches: Vec<(Option<NodeId>, Vec<&Path>)> = Vec::new();
            for path in group {
                let step = path.nodes.get(at + 1).copied();
                match branches.iter_mut().find(|(n, _)| *n == step) {
                    Some((_, runs)) => runs.push(path),
                    None => branches.push((step, vec![path])),
                }
            }
            branches.sort_by_key(|(_, runs)| std::cmp::Reverse(runs.len()));
            if let [(Some(_), _)] = branches.as_slice() {
                at += 1;
                continue;
            }
            let shared = at - from;
            if let [(None, _)] = branches.as_slice() {
                self.out.push_str(&format!(
                    "{pad}{} together for {shared} more step(s), ending at {}\n",
                    runs_named(group),
                    step_name(at)
                ));
                return Ok(());
            }
            self.out.push_str(&format!(
                "{pad}{shared} step(s) shared, then {} branches at {}:\n",
                branches.len(),
                step_name(at + 1)
            ));
            let envs = at + 1 == 1;
            let tools = if envs {
                self.tool_sets(&branches)?
            } else {
                Vec::new()
            };
            for (i, (node, runs)) in branches.iter().enumerate() {
                let said = match node {
                    None => "ends here".to_string(),
                    Some(id) if envs => self.env_excerpt(*id, &tools, i)?,
                    Some(id) => self.msg_excerpt(*id)?,
                };
                self.out
                    .push_str(&format!("{pad}- {}: {said}\n", runs_named(runs)));
                if node.is_some() && runs.len() > 1 {
                    self.split(runs, at + 1, depth + 1)?;
                }
            }
            return Ok(());
        }
    }

    fn node(&mut self, id: NodeId) -> Result<&NodeRecord> {
        if !self.nodes.contains_key(&id) {
            let node = self.plane.node(id)?.unwrap_or_else(|| NodeRecord {
                id,
                plane: self.plane.id(),
                external_key: None,
                labels: Vec::new(),
                properties: Default::default(),
            });
            self.nodes.insert(id, node);
        }
        Ok(&self.nodes[&id])
    }

    /// Each environment branch's tool definitions, by name.
    fn tool_sets(
        &mut self,
        branches: &[(Option<NodeId>, Vec<&Path>)],
    ) -> Result<Vec<Vec<(String, Value)>>> {
        let mut sets = Vec::new();
        for (node, _) in branches {
            let tools = match node {
                Some(id) => text(self.node(*id)?, "tools"),
                None => String::new(),
            };
            let defs = match serde_json::from_str::<Value>(&tools) {
                Ok(Value::Array(defs)) => defs,
                _ => Vec::new(),
            };
            sets.push(
                defs.into_iter()
                    .map(|d| (d["name"].as_str().unwrap_or_default().to_string(), d))
                    .collect(),
            );
        }
        Ok(sets)
    }

    /// An environment, and the tools whose definitions not every branch shares.
    fn env_excerpt(
        &mut self,
        id: NodeId,
        tools: &[Vec<(String, Value)>],
        i: usize,
    ) -> Result<String> {
        let system = text(self.node(id)?, "system");
        let mine = &tools[i];
        let mut differ: Vec<&str> = mine
            .iter()
            .filter(|(_, def)| !tools.iter().all(|set| set.iter().any(|(_, d)| d == def)))
            .map(|(name, _)| name.as_str())
            .collect();
        differ.sort_unstable();
        differ.dedup();
        let differ = if differ.is_empty() {
            "the same tools".to_string()
        } else {
            format!("its own definition of {}", differ.join(", "))
        };
        Ok(format!(
            "environment with {} tool(s), {differ}; system prompt of {} char(s)",
            mine.len(),
            system.chars().count()
        ))
    }

    /// A message: its role, then each block cut short.
    fn msg_excerpt(&mut self, id: NodeId) -> Result<String> {
        let node = self.node(id)?;
        let role = text(node, "role");
        let blocks = match serde_json::from_str::<Value>(&text(node, "content")) {
            Ok(Value::Array(blocks)) => blocks,
            _ => Vec::new(),
        };
        let parts: Vec<String> = blocks.iter().map(block_excerpt).collect();
        Ok(format!("{role}: {}", parts.join(" · ")))
    }
}

fn block_excerpt(block: &Value) -> String {
    let s = |k: &str| block[k].as_str().unwrap_or_default();
    match s("type") {
        "text" => format!("\"{}\"", cut(s("text"))),
        "tool_use" => format!("→ {} {}", s("name"), cut(&block["input"].to_string())),
        "tool_result" => format!(
            "← {} {}: {}",
            s("call"),
            if block["error"].as_bool() == Some(true) {
                "error"
            } else {
                "ok"
            },
            cut(s("content"))
        ),
        _ => format!("[{}]", s("kind")),
    }
}

/// `text` on one line, cut to [`BLOCK_CHARS`].
fn cut(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > BLOCK_CHARS {
        format!("{}…", flat.chars().take(BLOCK_CHARS).collect::<String>())
    } else {
        flat
    }
}

fn runs_named(runs: &[&Path]) -> String {
    let named: Vec<&str> = runs
        .iter()
        .take(RUNS_NAMED)
        .map(|p| p.run.as_str())
        .collect();
    let more = runs.len().saturating_sub(RUNS_NAMED);
    let more = if more > 0 {
        format!(" +{more}")
    } else {
        String::new()
    };
    format!("{} run(s) [{}{more}]", runs.len(), named.join(", "))
}

/// A position on a path, as a reader counts it.
fn step_name(at: usize) -> String {
    match at {
        0 => "the task".to_string(),
        1 => "the environment".to_string(),
        n => format!("message {}", n - 1),
    }
}
