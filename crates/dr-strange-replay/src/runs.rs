//! `runs`: what a `_runs` plane holds, task by task.
//!
//! Each task lists its runs oldest first, with each run's calls, model and
//! tokens, and says how many distinct environments and endings its runs
//! reached — one ending for every run is a task the model answers the same way
//! each time, as many endings as runs is one where no two runs agreed. A run
//! some of whose answers were served from recordings says how many, and how
//! much of its tokens they account for: those were never spent.
//!
//! A listing can be narrowed to one declared name (a harness's
//! `/run/<name>`), or every name a prefix begins, and summed up instead: one
//! line per declared name, with where its served answers came from.

use std::collections::BTreeMap;

use ahash::{AHashMap, AHashSet};
use dr_strange_core::{Dir, NodeId, NodeRecord, PlaneHandle, PropValue};

use crate::compare::Selector;
use crate::diverge::{Quote, task_line};
use crate::error::Result;
use crate::fold::{ENDS, NEXT, OF};
use crate::path::Paths;

/// Runs listed per task before the rest are only counted.
const RUNS_SHOWN: usize = 20;
/// Characters of a task's first line shown.
const TASK_CHARS: usize = 100;
/// Stands for runs no harness declared a name for.
const UNDECLARED: &str = "(none declared)";

/// What `runs` lists, and how.
#[derive(Debug, Clone, Copy, Default)]
pub struct Listing<'a> {
    /// Only tasks whose text or key contains this.
    pub task: Option<&'a str>,
    /// Only runs of this declared name, or of every name it begins.
    pub session: Option<&'a str>,
    /// Only runs this selector keeps.
    pub select: Option<&'a Selector>,
    /// At most this many tasks, or declared names in a summary.
    pub limit: Option<usize>,
    /// One line per declared name instead of every run.
    pub summary: bool,
    /// No message text: task keys and sizes only.
    pub withheld: bool,
}

/// Each task's runs.
type ByTask = AHashMap<NodeId, Vec<Run>>;
/// Each task's text and key.
type Texts = AHashMap<NodeId, (String, String)>;

/// One run, as the listing shows it.
struct Run {
    key: String,
    node: NodeRecord,
    task: NodeId,
    ending: Option<NodeId>,
}

/// The name a harness declared for `run`: its session without the `~n` the
/// recorder gives each conversation after the first.
pub(crate) fn declared_name(run: &NodeRecord) -> String {
    crate::live::base(&text(run, "session")).to_string()
}

/// The declared names `asked` selects in `plane`: the one it is, else every
/// one it begins.
pub(crate) fn declared(plane: &PlaneHandle<'_>, asked: &str) -> Result<AHashSet<String>> {
    let names: AHashSet<String> = plane
        .query()
        .scan_label("Run")
        .nodes()?
        .iter()
        .map(declared_name)
        .filter(|s| s.starts_with(asked))
        .collect();
    Ok(if names.contains(asked) {
        AHashSet::from_iter([asked.to_string()])
    } else {
        names
    })
}

/// How `asked` read as a declared name: the one it is, or the names it begins.
pub(crate) fn named(asked: &str, names: &AHashSet<String>) -> String {
    if names.len() == 1 && names.contains(asked) {
        format!("`{asked}`")
    } else {
        format!("{} declared name(s) beginning `{asked}`", names.len())
    }
}

/// The tasks and runs in `plane` that `ask` selects, listed as it says.
pub fn runs(plane: &PlaneHandle<'_>, ask: &Listing<'_>) -> Result<String> {
    let name = plane.name()?;
    let wanted = ask.session.map(|s| declared(plane, s)).transpose()?;
    if let (Some(asked), Some(names)) = (ask.session, &wanted)
        && names.is_empty()
    {
        return Ok(format!(
            "`{name}`: no declared name is or begins `{asked}`\nnext: `runs --summary` lists every declared name\n"
        ));
    }
    let (by_task, mut texts) = selected(plane, ask, wanted.as_ref())?;
    let mut tasks = Vec::new();
    let filters = described(&name, ask, wanted.as_ref());
    if ask.summary {
        return summary(
            plane,
            &filters,
            ask,
            by_task.into_values().flatten().collect(),
        );
    }
    for (id, runs) in by_task {
        let (text, key) = texts.remove(&id).unwrap_or_default();
        let envs = plane.neighbors(id, Dir::Out, Some(NEXT))?;
        let envs: AHashSet<NodeId> = envs.iter().map(|n| n.node).collect();
        tasks.push((key, text, envs.len(), runs));
    }
    tasks.sort_by(|a, b| b.3.len().cmp(&a.3.len()).then_with(|| a.0.cmp(&b.0)));

    let total: usize = tasks.iter().map(|t| t.3.len()).sum();
    let mut out = format!("{filters}: {total} run(s) of {} task(s)\n", tasks.len());
    let quote = if ask.withheld {
        Quote::Withheld
    } else {
        Quote::default()
    };
    let shown = ask.limit.unwrap_or(usize::MAX);
    let hidden = tasks.len().saturating_sub(shown);
    for (key, text, envs, mut runs) in tasks.into_iter().take(shown) {
        runs.sort_by_key(|r| text_of(r, "started"));
        let endings: AHashSet<Option<NodeId>> = runs.iter().map(|r| r.ending).collect();
        out.push_str(&format!(
            "\n{key} · {} run(s), {envs} environment(s), {} ending(s)\n  {}\n",
            runs.len(),
            endings.len(),
            task_line(&text, quote)
        ));
        for run in runs.iter().take(RUNS_SHOWN) {
            out.push_str(&line(run));
        }
        if runs.len() > RUNS_SHOWN {
            out.push_str(&format!("  … {} more\n", runs.len() - RUNS_SHOWN));
        }
    }
    if hidden > 0 {
        out.push_str(&format!(
            "\n… {hidden} more task(s): raise the limit to list them\n"
        ));
    }
    let narrowed = ask.task.is_some() || ask.session.is_some() || ask.select.is_some();
    out.push_str(if total == 0 && narrowed {
        "\nnext: `runs` with nothing narrowing it lists every task\n"
    } else if total == 0 {
        "\nnext: import runs with `drsg replay import <export> --apply`\n"
    } else {
        "\nnext: `diverge <task key>` shows where a task's runs split\n"
    });
    Ok(out)
}

/// Each task's runs that `ask` selects, of the declared names `wanted` if
/// given, and each such task's text and key.
fn selected(
    plane: &PlaneHandle<'_>,
    ask: &Listing<'_>,
    wanted: Option<&AHashSet<String>>,
) -> Result<(ByTask, Texts)> {
    let mut paths = Paths::new(plane);
    let mut by_task = ByTask::new();
    let mut texts = Texts::new();
    for node in plane.query().scan_label("Run").nodes()? {
        if wanted.is_some_and(|w| !w.contains(&declared_name(&node))) {
            continue;
        }
        let Some(of) = plane
            .neighbors(node.id, Dir::Out, Some(OF))?
            .first()
            .copied()
        else {
            continue;
        };
        if let Some(select) = ask.select
            && !select.lists(plane, &mut paths, &node, of.node)?
        {
            continue;
        }
        if !texts.contains_key(&of.node) {
            let Some(task) = plane.node(of.node)? else {
                continue;
            };
            texts.insert(
                of.node,
                (text(&task, "text"), task.external_key.unwrap_or_default()),
            );
        }
        let (text, key) = &texts[&of.node];
        if ask
            .task
            .is_some_and(|t| !text.contains(t) && !key.contains(t))
        {
            continue;
        }
        let ending = plane
            .neighbors(node.id, Dir::Out, Some(ENDS))?
            .first()
            .map(|n| n.node);
        by_task.entry(of.node).or_default().push(Run {
            key: node.external_key.clone().unwrap_or_default(),
            node,
            task: of.node,
            ending,
        });
    }
    Ok((by_task, texts))
}

/// The plane's name and what the listing was narrowed by.
fn described(name: &str, ask: &Listing<'_>, wanted: Option<&AHashSet<String>>) -> String {
    let mut out = format!("`{name}`");
    if let (Some(asked), Some(names)) = (ask.session, wanted) {
        out.push_str(&format!(" · {}", named(asked, names)));
    }
    if let Some(select) = ask.select {
        out.push_str(&format!(" · selected by `{}`", select.written()));
    }
    if let Some(task) = ask.task {
        out.push_str(&format!(" · tasks matching `{task}`"));
    }
    out
}

/// What one declared name adds up to.
#[derive(Default)]
struct Sum {
    runs: usize,
    tasks: AHashSet<NodeId>,
    calls: i64,
    replayed: i64,
    models: BTreeMap<String, usize>,
    first: String,
    last: String,
    tokens: [i64; 4],
    replayed_tokens: [i64; 4],
    /// Where its served answers came from: by session, model and parameters.
    sources: BTreeMap<(String, String, String), usize>,
}

/// The four token counts, in the order a listing names them.
const TOKENS: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
];

impl Sum {
    /// Adds `run` to the sum.
    fn add(&mut self, run: &Run) {
        self.runs += 1;
        self.tasks.insert(run.task);
        self.calls += int(&run.node, "calls");
        self.replayed += int(&run.node, "replayed_calls");
        *self.models.entry(text(&run.node, "model")).or_default() += 1;
        let started = text(&run.node, "started");
        if self.first.is_empty() || started < self.first {
            self.first.clone_from(&started);
        }
        if started > self.last {
            self.last = started;
        }
        for (i, k) in TOKENS.iter().enumerate() {
            self.tokens[i] += int(&run.node, k);
            self.replayed_tokens[i] += int(&run.node, &format!("replayed_{k}"));
        }
    }

    /// The sum as a listing shows it, under `session`.
    fn render(&self, session: &str) -> String {
        let models: Vec<String> = self
            .models
            .iter()
            .map(|(m, n)| format!("{} ×{n}", if m.is_empty() { "?" } else { m }))
            .collect();
        let (served, of_which) = if self.replayed > 0 {
            (
                format!(", {} served from recordings", self.replayed),
                format!(", of which served {}", counts(&self.replayed_tokens)),
            )
        } else {
            (String::new(), String::new())
        };
        let mut out = format!(
            "\n{session} · {} conversation(s) of {} task(s) · {} call(s){served} · tokens {}{of_which} · {} · {} → {}\n",
            self.runs,
            self.tasks.len(),
            self.calls,
            counts(&self.tokens),
            models.join(", "),
            self.first,
            self.last
        );
        for ((from, model, params), n) in &self.sources {
            let params = if params.is_empty() {
                String::new()
            } else {
                format!(" · {params}")
            };
            out.push_str(&format!(
                "  served from {from} · {} ×{n}{params}\n",
                if model.is_empty() { "?" } else { model }
            ));
        }
        out
    }
}

/// Reads where served answers came from, each source run's name read once.
struct Sources<'p, 'db> {
    plane: &'p PlaneHandle<'db>,
    paths: Paths<'p, 'db>,
    names: AHashMap<String, String>,
}

impl Sources<'_, '_> {
    /// Counts each answer of `run` served from a recording into `sum`, by the
    /// declared name of the run it came from, its model and its parameters.
    fn count(&mut self, run: &Run, sum: &mut Sum) -> Result<()> {
        if text(&run.node, "served") != "replay" {
            return Ok(());
        }
        let path = self.paths.of_run(run.key.clone(), run.task)?;
        for hop in &path.hops {
            let Some(edge) = self.plane.edge(*hop)? else {
                continue;
            };
            let p = |k: &str| match edge.properties.get(k).map(|p| &p.value) {
                Some(PropValue::Str(s)) => s.clone(),
                _ => String::new(),
            };
            if p("served") != "replay" {
                continue;
            }
            let from = self.name_of(&p("replayed_from"))?;
            *sum.sources
                .entry((from, p("model"), p("params")))
                .or_default() += 1;
        }
        Ok(())
    }

    /// The declared name of the run keyed `key`.
    fn name_of(&mut self, key: &str) -> Result<String> {
        if !self.names.contains_key(key) {
            let name = match self.plane.node_by_key(key)? {
                Some(node) => or_undeclared(declared_name(&node)),
                None if key.is_empty() => "a run not named".to_string(),
                None => "a run since forgotten".to_string(),
            };
            self.names.insert(key.to_string(), name);
        }
        Ok(self.names[key].clone())
    }
}

/// `name`, or what stands for no name declared.
fn or_undeclared(name: String) -> String {
    if name.is_empty() {
        UNDECLARED.to_string()
    } else {
        name
    }
}

/// One line per declared name: its conversations, calls live and served,
/// tokens, models and first and last start, then where its served answers
/// came from.
fn summary(
    plane: &PlaneHandle<'_>,
    filters: &str,
    ask: &Listing<'_>,
    runs: Vec<Run>,
) -> Result<String> {
    let mut sums: BTreeMap<String, Sum> = BTreeMap::new();
    let mut sources = Sources {
        plane,
        paths: Paths::new(plane),
        names: AHashMap::new(),
    };
    for run in &runs {
        let sum = sums
            .entry(or_undeclared(declared_name(&run.node)))
            .or_default();
        sum.add(run);
        sources.count(run, sum)?;
    }
    let mut out = format!(
        "{filters}: {} declared name(s), {} run(s)\n",
        sums.len(),
        runs.len()
    );
    let shown = ask.limit.unwrap_or(usize::MAX);
    for (session, sum) in sums.iter().take(shown) {
        out.push_str(&sum.render(session));
    }
    if sums.len() > shown {
        out.push_str(&format!(
            "\n… {} more declared name(s): raise the limit to list them\n",
            sums.len() - shown
        ));
    }
    out.push_str("\nnext: `runs --session <name>` lists one name's runs; `diff <A> <B>` sets two against each other\n");
    Ok(out)
}

/// Token counts in the order [`TOKENS`] names them.
fn counts(t: &[i64; 4]) -> String {
    format!(
        "in {} out {} cache read {} write {}",
        t[0], t[1], t[2], t[3]
    )
}

fn line(run: &Run) -> String {
    let p = |k| text(&run.node, k);
    let changed = int(&run.node, "env_changes");
    let replayed = match run.node.properties.get("replayed_calls") {
        Some(_) if int(&run.node, "replayed_calls") > 0 => {
            format!(", {} replayed", int(&run.node, "replayed_calls"))
        }
        None if p("served") == "replay" => ", some replayed, not counted".to_string(),
        _ => String::new(),
    };
    let replayed_tokens = if int(&run.node, "replayed_calls") > 0 {
        format!(", of which replayed {}", tokens(&run.node, "replayed_"))
    } else {
        String::new()
    };
    format!(
        "  {} {} {}{} · {} call(s){replayed} · {} · tokens {}{replayed_tokens}{}\n",
        run.key,
        p("source"),
        p("started"),
        at(&p("rev"), &p("base"), &p("rev_by")),
        int(&run.node, "calls"),
        p("model"),
        tokens(&run.node, ""),
        if changed > 0 {
            format!(" · system or tools changed {changed}×")
        } else {
            String::new()
        }
    )
}

/// A run's token counts whose keys start with `prefix`.
fn tokens(node: &NodeRecord, prefix: &str) -> String {
    let n = |k: &str| int(node, &format!("{prefix}{k}"));
    format!(
        "in {} out {} cache read {} write {}",
        n("input_tokens"),
        n("output_tokens"),
        n("cache_read_tokens"),
        n("cache_write_tokens")
    )
}

/// A task's first line, cut to a width a listing can hold.
pub(crate) fn headline(text: &str) -> String {
    let first = text.lines().next().unwrap_or_default();
    let cut: String = first.chars().take(TASK_CHARS).collect();
    if cut.len() < first.len() || text.lines().nth(1).is_some() {
        format!("{cut} …")
    } else {
        cut
    }
}

/// ` @ <commit>` for a run made at a commit, ` (by hand)` after it when it was
/// stamped by hand, ` @ <base>+dirty` for one made on uncommitted code, and
/// nothing for a run never stamped.
fn at(rev: &str, base: &str, by: &str) -> String {
    let short = |sha: &str| sha[..sha.len().min(12)].to_string();
    match (rev, base) {
        ("", "") => String::new(),
        ("", base) => format!(" @ {}+dirty", short(base)),
        (rev, _) if by.is_empty() => format!(" @ {}", short(rev)),
        (rev, _) => format!(" @ {} (by {by})", short(rev)),
    }
}

fn text_of(run: &Run, key: &str) -> String {
    text(&run.node, key)
}

pub(crate) fn text(node: &NodeRecord, key: &str) -> String {
    match node.properties.get(key).map(|p| &p.value) {
        Some(PropValue::Str(s)) => s.clone(),
        _ => String::new(),
    }
}

pub(crate) fn int(node: &NodeRecord, key: &str) -> i64 {
    match node.properties.get(key).map(|p| &p.value) {
        Some(PropValue::Int(n)) => *n,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::at;

    #[test]
    fn a_run_reads_as_its_commit_or_its_base_and_dirty() {
        let sha = "0123456789abcdef0123";
        assert_eq!(at(sha, sha, ""), " @ 0123456789ab");
        assert_eq!(at("", sha, ""), " @ 0123456789ab+dirty");
        assert_eq!(at(sha, sha, "hand"), " @ 0123456789ab (by hand)");
        assert_eq!(at("", "", ""), "");
    }
}
