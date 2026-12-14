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
//! `/run/<name>`), or every name a prefix begins.

use ahash::{AHashMap, AHashSet};
use dr_strange_core::{Dir, NodeId, NodeRecord, PlaneHandle, PropValue};

use crate::compare::Selector;
use crate::error::Result;
use crate::fold::{ENDS, NEXT, OF};
use crate::path::Paths;

/// Runs listed per task before the rest are only counted.
const RUNS_SHOWN: usize = 20;
/// Characters of a task's first line shown.
const TASK_CHARS: usize = 100;

/// What `runs` lists, and how.
#[derive(Debug, Clone, Copy, Default)]
pub struct Listing<'a> {
    /// Only tasks whose text or key contains this.
    pub task: Option<&'a str>,
    /// Only runs of this declared name, or of every name it begins.
    pub session: Option<&'a str>,
    /// Only runs this selector keeps.
    pub select: Option<&'a Selector>,
    /// At most this many tasks.
    pub limit: Option<usize>,
}

/// Each task's runs.
type ByTask = AHashMap<NodeId, Vec<Run>>;
/// Each task's text and key.
type Texts = AHashMap<NodeId, (String, String)>;

/// One run, as the listing shows it.
struct Run {
    key: String,
    node: NodeRecord,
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
            "`{name}`: no declared name is or begins `{asked}`\nnext: `runs` without `--session` lists every run\n"
        ));
    }
    let (by_task, mut texts) = selected(plane, ask, wanted.as_ref())?;
    let mut tasks = Vec::new();
    let filters = described(&name, ask, wanted.as_ref());
    for (id, runs) in by_task {
        let (text, key) = texts.remove(&id).unwrap_or_default();
        let envs = plane.neighbors(id, Dir::Out, Some(NEXT))?;
        let envs: AHashSet<NodeId> = envs.iter().map(|n| n.node).collect();
        tasks.push((key, text, envs.len(), runs));
    }
    tasks.sort_by(|a, b| b.3.len().cmp(&a.3.len()).then_with(|| a.0.cmp(&b.0)));

    let total: usize = tasks.iter().map(|t| t.3.len()).sum();
    let mut out = format!("{filters}: {total} run(s) of {} task(s)\n", tasks.len());
    let shown = ask.limit.unwrap_or(usize::MAX);
    let hidden = tasks.len().saturating_sub(shown);
    for (key, text, envs, mut runs) in tasks.into_iter().take(shown) {
        runs.sort_by_key(|r| text_of(r, "started"));
        let endings: AHashSet<Option<NodeId>> = runs.iter().map(|r| r.ending).collect();
        out.push_str(&format!(
            "\n{key} · {} run(s), {envs} environment(s), {} ending(s)\n  {}\n",
            runs.len(),
            endings.len(),
            headline(&text)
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
