//! `diverge`: where one task's runs split, and what each branch said there.
//!
//! Each run's path is rebuilt from its own `NEXT` edges, then the paths are
//! walked together: steps every run shares are counted, and at the first step
//! where they differ each branch is named with the runs that took it and an
//! excerpt of what was said, then walked on its own. A split at the
//! environment names the tools whose definitions differ, since that is a
//! harness change rather than the model's. How much of each message is quoted
//! is the caller's to say ([`Quote`]): cut short, whole, or none at all.

use ahash::AHashMap;
use dr_strange_core::{NodeId, NodeRecord, PlaneHandle};
use serde_json::Value;

use crate::error::Result;
use crate::media::Media;
use crate::path::{Path, Paths};
use crate::runs::{headline, text};

/// Runs named in a branch before the rest are only counted.
const RUNS_NAMED: usize = 3;
/// Characters of one block shown in an excerpt unless asked otherwise.
pub const BLOCK_CHARS: usize = 80;
/// Tasks listed when the one asked for is ambiguous.
const CANDIDATES: usize = 10;

/// How much of a message a listing quotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quote {
    /// Each block on one line, cut to this many characters.
    Cut(usize),
    /// Each block whole.
    Whole,
    /// No message text: roles, block kinds, sizes and node keys only.
    Withheld,
}

impl Default for Quote {
    fn default() -> Self {
        Self::Cut(BLOCK_CHARS)
    }
}

/// Where the runs of the task `task` names (its key, or text it contains)
/// split, each message quoted as `quote` says.
pub fn diverge(plane: &PlaneHandle<'_>, task: &str, quote: Quote) -> Result<String> {
    let name = plane.name()?;
    let task = match resolve(plane, task)? {
        Resolved::One(node) => node,
        Resolved::Many(nodes) => return Ok(candidates(&name, task, &nodes, "diverge", quote)),
        Resolved::None => {
            return Ok(format!(
                "`{name}`: no task matches `{task}`\nnext: `runs` lists every task with its key\n"
            ));
        }
    };
    let task_key = task.external_key.clone().unwrap_or_default();
    let paths = Paths::new(plane).of_task(task.id)?;
    let mut out = format!(
        "`{name}` · {task_key} · {} run(s)\n  {}\n\n",
        paths.len(),
        task_line(&text(&task, "text"), quote)
    );
    if paths.len() < 2 {
        out.push_str("one run: nothing to diverge from\n");
    } else {
        let mut walk = Walk {
            plane,
            out: String::new(),
            nodes: AHashMap::new(),
            quote,
        };
        walk.split(&paths.iter().collect::<Vec<_>>(), 0, 0)?;
        out.push_str(&walk.out);
    }
    out.push_str(&format!(
        "\nnext: `runs --task {task_key}` lists these runs with their tokens\n"
    ));
    Ok(out)
}

/// What a task named by key or text resolved to.
pub(crate) enum Resolved {
    One(NodeRecord),
    Many(Vec<NodeRecord>),
    None,
}

/// The task `asked` names: its key, or text it contains.
pub(crate) fn resolve(plane: &PlaneHandle<'_>, asked: &str) -> Result<Resolved> {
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

/// The tasks an ambiguous name matched, and the `verb` to retry with a key.
pub(crate) fn candidates(
    name: &str,
    asked: &str,
    nodes: &[NodeRecord],
    verb: &str,
    quote: Quote,
) -> String {
    let mut out = format!("`{name}`: {} tasks match `{asked}`\n", nodes.len());
    for node in nodes.iter().take(CANDIDATES) {
        out.push_str(&format!(
            "  {}  {}\n",
            node.external_key.as_deref().unwrap_or_default(),
            task_line(&text(node, "text"), quote)
        ));
    }
    if nodes.len() > CANDIDATES {
        out.push_str(&format!("  … {} more\n", nodes.len() - CANDIDATES));
    }
    out.push_str(&format!("next: `{verb}` on one of these keys\n"));
    out
}

/// Where a group of runs first differs.
pub(crate) struct Fork {
    /// The steps every run shares before it.
    pub shared: usize,
    /// The step they differ at, as a reader counts it.
    pub at: String,
    /// Each branch, most runs first: the runs that took it, as indices into
    /// the paths given, and what it holds there.
    pub branches: Vec<(Vec<usize>, String)>,
}

/// The first step where `paths` differ, each branch quoted as `quote` says;
/// none when every run is the same.
pub(crate) fn first_fork(
    plane: &PlaneHandle<'_>,
    paths: &[&Path],
    quote: Quote,
) -> Result<Option<Fork>> {
    let mut at = 0;
    loop {
        let branches = branches_at(paths, at);
        match branches.as_slice() {
            [(Some(_), _)] => at += 1,
            [(None, _)] => return Ok(None),
            _ => {
                let mut walk = Walk {
                    plane,
                    out: String::new(),
                    nodes: AHashMap::new(),
                    quote,
                };
                let said = walk.said(&branches, at)?;
                let index = |p: &&Path| paths.iter().position(|q| std::ptr::eq(*q, *p));
                return Ok(Some(Fork {
                    shared: at,
                    at: step_name(at + 1),
                    branches: branches
                        .iter()
                        .zip(said)
                        .map(|((_, runs), said)| (runs.iter().filter_map(index).collect(), said))
                        .collect(),
                }));
            }
        }
    }
}

/// `group` split by the node each run reaches after position `at`, most runs first.
fn branches_at<'a>(group: &[&'a Path], at: usize) -> Vec<(Option<NodeId>, Vec<&'a Path>)> {
    let mut branches: Vec<(Option<NodeId>, Vec<&Path>)> = Vec::new();
    for path in group {
        let step = path.nodes.get(at + 1).copied();
        match branches.iter_mut().find(|(n, _)| *n == step) {
            Some((_, runs)) => runs.push(path),
            None => branches.push((step, vec![path])),
        }
    }
    branches.sort_by_key(|(_, runs)| std::cmp::Reverse(runs.len()));
    branches
}

struct Walk<'p, 'db> {
    plane: &'p PlaneHandle<'db>,
    out: String,
    nodes: AHashMap<NodeId, NodeRecord>,
    quote: Quote,
}

impl Walk<'_, '_> {
    /// Walks `group` on from position `from`, every run in it agreeing up to there.
    fn split(&mut self, group: &[&Path], from: usize, depth: usize) -> Result<()> {
        let pad = "  ".repeat(depth);
        let mut at = from;
        loop {
            let branches = branches_at(group, at);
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
            let said = self.said(&branches, at)?;
            for ((node, runs), said) in branches.iter().zip(said) {
                self.out
                    .push_str(&format!("{pad}- {}: {said}\n", runs_named(runs)));
                if node.is_some() && runs.len() > 1 {
                    self.split(runs, at + 1, depth + 1)?;
                }
            }
            return Ok(());
        }
    }

    /// What each branch holds at the step after `at`.
    fn said(
        &mut self,
        branches: &[(Option<NodeId>, Vec<&Path>)],
        at: usize,
    ) -> Result<Vec<String>> {
        let envs = at + 1 == 1;
        let tools = if envs {
            self.tool_sets(branches)?
        } else {
            Vec::new()
        };
        let mut out = Vec::new();
        for (i, (node, _)) in branches.iter().enumerate() {
            out.push(match node {
                None => "ends here".to_string(),
                Some(id) if envs => self.env_excerpt(*id, &tools, i)?,
                Some(id) => self.msg_excerpt(*id)?,
            });
        }
        Ok(out)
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
        let quote = self.quote;
        let mut differ: Vec<(&str, &Value)> = mine
            .iter()
            .filter(|(_, def)| !tools.iter().all(|set| set.iter().any(|(_, d)| d == def)))
            .map(|(name, def)| (name.as_str(), def))
            .collect();
        differ.sort_unstable_by_key(|(name, _)| *name);
        differ.dedup_by_key(|(name, _)| *name);
        let differ = if differ.is_empty() {
            "the same tools".to_string()
        } else {
            let each: Vec<String> = differ
                .iter()
                .map(|(name, def)| match quote {
                    Quote::Withheld => (*name).to_string(),
                    _ => tool_change(name, def, tools, i),
                })
                .collect();
            format!("its own definition of {}", each.join("; "))
        };
        Ok(format!(
            "environment with {} tool(s), {differ}; system prompt of {} char(s)",
            mine.len(),
            system.chars().count()
        ))
    }

    /// A message: its role, then each block quoted as the walk says.
    fn msg_excerpt(&mut self, id: NodeId) -> Result<String> {
        let quote = self.quote;
        Ok(message(self.node(id)?, quote))
    }
}

/// How branch `i`'s definition of tool `name` differs from another branch's:
/// where they first part, and its own text there; just the name when no other
/// branch defines the tool.
fn tool_change(name: &str, def: &Value, tools: &[Vec<(String, Value)>], i: usize) -> String {
    let other = tools
        .iter()
        .enumerate()
        .filter(|(j, _)| *j != i)
        .find_map(|(_, set)| set.iter().find(|(n, d)| n == name && d != def));
    match other.and_then(|(_, d)| first_difference(def, d, String::new())) {
        Some((at, mine)) if at.is_empty() => format!("{name} ({mine})"),
        Some((at, mine)) => format!("{name} ({at}: {mine})"),
        None => name.to_string(),
    }
}

/// The first place, as a dotted path, where `a` differs from `b`, and `a`'s
/// value there; a string is shown from shortly before the first character that differs.
fn first_difference(a: &Value, b: &Value, at: String) -> Option<(String, String)> {
    let join = |key: &str| {
        if at.is_empty() {
            key.to_string()
        } else {
            format!("{at}.{key}")
        }
    };
    match (a, b) {
        _ if a == b => None,
        (Value::Object(x), Value::Object(y)) => {
            let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
            keys.sort_unstable();
            keys.dedup();
            keys.into_iter().find_map(|k| match (x.get(k), y.get(k)) {
                (Some(va), Some(vb)) => first_difference(va, vb, join(k)),
                (Some(va), None) => Some((join(k), format!("added {}", cut(&va.to_string())))),
                (None, _) => Some((join(k), "removed".to_string())),
            })
        }
        (Value::Array(x), Value::Array(y)) => {
            (0..x.len().max(y.len())).find_map(|n| match (x.get(n), y.get(n)) {
                (Some(va), Some(vb)) => first_difference(va, vb, join(&n.to_string())),
                (Some(va), None) => Some((
                    join(&n.to_string()),
                    format!("added {}", cut(&va.to_string())),
                )),
                (None, _) => Some((join(&n.to_string()), "removed".to_string())),
            })
        }
        (Value::String(x), Value::String(y)) => {
            let same = x.chars().zip(y.chars()).take_while(|(p, q)| p == q).count();
            let from = same.saturating_sub(BLOCK_CHARS / 4);
            let tail: String = x.chars().skip(from).collect();
            let lead = if from > 0 { "…" } else { "" };
            Some((at, format!("\"{lead}{}\"", cut(&tail))))
        }
        _ => Some((at, cut(&a.to_string()))),
    }
}

/// A message node: its role, then each block quoted as `quote` says; with
/// the text withheld, its key stands in for what it said.
pub(crate) fn message(node: &NodeRecord, quote: Quote) -> String {
    let role = text(node, "role");
    let blocks = match serde_json::from_str::<Value>(&text(node, "content")) {
        Ok(Value::Array(blocks)) => blocks,
        _ => Vec::new(),
    };
    let parts: Vec<String> = blocks.iter().map(|b| block(b, quote)).collect();
    let sep = if quote == Quote::Whole { "\n" } else { " · " };
    match quote {
        Quote::Withheld => format!(
            "{role} {}: {}",
            node.external_key.as_deref().unwrap_or_default(),
            parts.join(sep)
        ),
        _ => format!("{role}: {}", parts.join(sep)),
    }
}

/// One content block quoted as `quote` says.
fn block(block: &Value, quote: Quote) -> String {
    let s = |k: &str| block[k].as_str().unwrap_or_default();
    let said = |text: &str| match quote {
        Quote::Withheld => format!("{} char(s)", text.chars().count()),
        _ => quoted(text, quote),
    };
    if let Some(m) = Media::stored(block) {
        return m.label();
    }
    match s("type") {
        "text" if quote == Quote::Withheld => format!("text {}", said(s("text"))),
        "text" => format!("\"{}\"", said(s("text"))),
        "tool_use" => format!("→ {} {}", s("name"), said(&block["input"].to_string())),
        "tool_result" => format!(
            "← {} {}: {}",
            s("call"),
            if block["error"].as_bool() == Some(true) {
                "error"
            } else {
                "ok"
            },
            result(s("content"), &block["media"], said)
        ),
        _ => format!("[{}]", s("kind")),
    }
}

/// A tool result's text as `said` quotes it, then a label for each media part
/// it carried; the text left out when it carried only media.
fn result(content: &str, media: &Value, said: impl Fn(&str) -> String) -> String {
    let labels: Vec<String> = media
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Media::stored)
        .map(|m| m.label())
        .collect();
    let text = (!content.is_empty() || labels.is_empty()).then(|| said(content));
    text.into_iter().chain(labels).collect::<Vec<_>>().join(" ")
}

/// `text` as `quote` says: on one line and cut short, or whole as it is.
fn quoted(text: &str, quote: Quote) -> String {
    match quote {
        Quote::Whole => text.to_string(),
        Quote::Cut(chars) => cut_to(text, chars),
        Quote::Withheld => String::new(),
    }
}

/// `text` on one line, cut to [`BLOCK_CHARS`].
fn cut(text: &str) -> String {
    cut_to(text, BLOCK_CHARS)
}

/// `text` on one line, cut to `chars` characters.
fn cut_to(text: &str, chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > chars {
        format!("{}…", flat.chars().take(chars).collect::<String>())
    } else {
        flat
    }
}

/// A task's first line, or with the text withheld only its size.
pub(crate) fn task_line(text: &str, quote: Quote) -> String {
    match quote {
        Quote::Withheld => format!("({} char(s))", text.chars().count()),
        _ => headline(text),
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_difference_is_named_by_its_path_and_shown_from_where_it_starts() {
        let first = |a: Value, b: Value| first_difference(&a, &b, String::new());
        let base =
            json!({"name": "calc", "input_schema": {"properties": {"x": {"type": "number"}}}});
        let typed =
            json!({"name": "calc", "input_schema": {"properties": {"x": {"type": "string"}}}});
        assert_eq!(
            first(typed, base.clone()),
            Some(("input_schema.properties.x.type".into(), "\"string\"".into()))
        );
        let long = "a".repeat(100);
        let (at, shown) = first(
            json!({"d": format!("{long}X")}),
            json!({"d": format!("{long}Y")}),
        )
        .unwrap();
        assert_eq!(at, "d");
        assert!(
            shown.starts_with("\"…") && shown.ends_with("aX\""),
            "{shown}"
        );
        assert_eq!(
            first(json!({"a": 1, "b": 2}), json!({"a": 1})),
            Some(("b".into(), "added 2".into()))
        );
        assert_eq!(
            first(json!([1]), json!([1, 2])),
            Some(("1".into(), "removed".into()))
        );
        assert_eq!(first(base.clone(), base), None);
    }

    #[test]
    fn a_changed_tool_says_where_its_definition_parts_and_a_new_one_is_named() {
        let tool = |d: &str| {
            (
                String::from("calc"),
                json!({"name": "calc", "description": d}),
            )
        };
        let sets = vec![vec![tool("adds")], vec![tool("sums")]];
        assert_eq!(
            tool_change("calc", &sets[0][0].1, &sets, 0),
            "calc (description: \"adds\")"
        );
        let only = vec![vec![tool("adds")], vec![]];
        assert_eq!(tool_change("calc", &only[0][0].1, &only, 0), "calc");
    }
}

#[cfg(test)]
mod lean_tests;
