//! `runs`: what a `_runs` plane holds, task by task.
//!
//! Each task lists its runs oldest first, with each run's calls, model and
//! tokens, and says how many distinct environments and endings its runs
//! reached — one ending for every run is a task the model answers the same way
//! each time, as many endings as runs is one where no two runs agreed. A run
//! some of whose answers were served from recordings says how many, and how
//! much of its tokens they account for: those were never spent.

use ahash::{AHashMap, AHashSet};
use dr_strange_core::{Dir, NodeId, NodeRecord, PlaneHandle, PropValue};

use crate::error::Result;
use crate::fold::{ENDS, NEXT, OF};

/// Runs listed per task before the rest are only counted.
const RUNS_SHOWN: usize = 20;
/// Characters of a task's first line shown.
const TASK_CHARS: usize = 100;

/// One run, as the listing shows it.
struct Run {
    key: String,
    node: NodeRecord,
    ending: Option<NodeId>,
}

/// Every task in `plane` and its runs; with `task`, only tasks whose text or
/// key contains it.
pub fn runs(plane: &PlaneHandle<'_>, task: Option<&str>) -> Result<String> {
    let name = plane.name()?;
    let mut by_task: AHashMap<NodeId, Vec<Run>> = AHashMap::new();
    for node in plane.query().scan_label("Run").nodes()? {
        let Some(of) = plane
            .neighbors(node.id, Dir::Out, Some(OF))?
            .first()
            .copied()
        else {
            continue;
        };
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

    let mut tasks = Vec::new();
    for (id, runs) in by_task {
        let Some(node) = plane.node(id)? else {
            continue;
        };
        let text = text(&node, "text");
        let key = node.external_key.unwrap_or_default();
        if task.is_some_and(|t| !text.contains(t) && !key.contains(t)) {
            continue;
        }
        let envs = plane.neighbors(id, Dir::Out, Some(NEXT))?;
        let envs: AHashSet<NodeId> = envs.iter().map(|n| n.node).collect();
        tasks.push((key, text, envs.len(), runs));
    }
    tasks.sort_by(|a, b| b.3.len().cmp(&a.3.len()).then_with(|| a.0.cmp(&b.0)));

    let total: usize = tasks.iter().map(|t| t.3.len()).sum();
    let mut out = format!(
        "`{name}`: {total} run(s) of {} task(s){}\n",
        tasks.len(),
        task.map(|t| format!(" matching `{t}`")).unwrap_or_default()
    );
    for (key, text, envs, mut runs) in tasks {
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
    out.push_str(if total == 0 {
        "\nnext: import runs with `drsg replay import <export> --apply`\n"
    } else {
        "\nnext: `diverge <task key>` shows where a task's runs split\n"
    });
    Ok(out)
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
