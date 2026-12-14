//! `diff`: two executions of a pipeline, conversation by conversation.
//!
//! Each side is a declared name, or every name a prefix begins. A task both
//! sides asked either ends the same on both, which is counted, or does not,
//! which is listed with both run keys and the step where the two first part.
//! A side with several runs of one task is listed apart unless every run on
//! both sides ends the same, since picking one would hide the others. Tasks
//! only one side asked are counted, and listed on request.

use std::collections::BTreeMap;

use ahash::AHashSet;
use dr_strange_core::{Dir, NodeId, PlaneHandle};

use crate::diverge::{Quote, first_fork, task_line};
use crate::error::Result;
use crate::fold::{ENDS, OF};
use crate::path::Paths;
use crate::runs::{declared, declared_name, named, text};

/// Run keys named per side before the rest are only counted.
const RUNS_NAMED: usize = 3;

/// What `diff` sets against each other, and how it lists them.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sides<'a> {
    /// Side A: a declared name, or a prefix of several.
    pub a: &'a str,
    /// Side B, written as side A is.
    pub b: &'a str,
    /// List the tasks only one side asked, not just count them.
    pub unmatched: bool,
    /// No message text: task keys and run keys only.
    pub withheld: bool,
}

/// One side's runs of one task: each run's key and ending.
type Runs = Vec<(String, Option<NodeId>)>;

/// Each task's runs on side A and on side B.
type Tasks = BTreeMap<NodeId, (Runs, Runs)>;

/// Two executions in `plane` against each other, task by task.
pub fn diff(plane: &PlaneHandle<'_>, sides: &Sides<'_>) -> Result<String> {
    let name = plane.name()?;
    let (a, b) = (declared(plane, sides.a)?, declared(plane, sides.b)?);
    for (asked, names) in [(sides.a, &a), (sides.b, &b)] {
        if names.is_empty() {
            return Ok(format!(
                "`{name}`: no declared name is or begins `{asked}`\nnext: `runs --summary` lists every declared name\n"
            ));
        }
    }
    let (tasks, both) = by_task(plane, &a, &b)?;
    let quote = if sides.withheld {
        Quote::Withheld
    } else {
        Quote::default()
    };
    let sorted = sort(plane, &tasks, quote)?;
    let Sorted {
        same,
        different,
        several,
        only_a,
        only_b,
    } = sorted;
    let side = |label: &str, asked: &str, names: &AHashSet<String>, pick: usize| {
        let (runs, tasks) = tasks.values().fold((0, 0), |(r, t), sides| {
            let n = if pick == 0 {
                sides.0.len()
            } else {
                sides.1.len()
            };
            (r + n, t + usize::from(n > 0))
        });
        format!(
            "  {label}: {} · {runs} conversation(s) of {tasks} task(s)\n",
            named(asked, names)
        )
    };
    let mut out = format!("`{name}` · diff\n");
    out.push_str(&side("A", sides.a, &a, 0));
    out.push_str(&side("B", sides.b, &b, 1));
    if both > 0 {
        out.push_str(&format!("  {both} run(s) are on both sides\n"));
    }
    out.push_str(&format!(
        "\n{} task(s) on both sides: {same} end the same, {} differently, {} with several runs on a side\n",
        same + different.len() + several.len(),
        different.len(),
        several.len()
    ));
    if !different.is_empty() {
        out.push_str(&format!("\nending differently ({})\n", different.len()));
        out.push_str(&different.concat());
    }
    if !several.is_empty() {
        out.push_str(&format!(
            "\nseveral runs on a side, not all ending the same ({})\n",
            several.len()
        ));
        out.push_str(&several.concat());
    }
    for (label, only) in [("A", &only_a), ("B", &only_b)] {
        out.push_str(&format!("\nonly in {label}: {} task(s)\n", only.len()));
        if sides.unmatched {
            out.push_str(&only.concat());
        }
    }
    if !sides.unmatched && only_a.len() + only_b.len() > 0 {
        out.push_str("  (list them with `--unmatched`)\n");
    }
    out.push_str(
        "\nnext: `diverge <task key>` shows where a task's runs split; `show <run key>` reads one whole\n",
    );
    Ok(out)
}

/// Each task's runs on side A, whose declared names are `a`, and on side B,
/// and how many runs are on both sides.
fn by_task(
    plane: &PlaneHandle<'_>,
    a: &AHashSet<String>,
    b: &AHashSet<String>,
) -> Result<(Tasks, usize)> {
    let mut tasks = Tasks::new();
    let mut both = 0;
    for node in plane.query().scan_label("Run").nodes()? {
        let session = declared_name(&node);
        let (in_a, in_b) = (a.contains(&session), b.contains(&session));
        if !in_a && !in_b {
            continue;
        }
        both += usize::from(in_a && in_b);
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
        let key = node.external_key.unwrap_or_default();
        let entry = tasks.entry(of.node).or_default();
        if in_a {
            entry.0.push((key.clone(), ending));
        }
        if in_b {
            entry.1.push((key, ending));
        }
    }

    Ok((tasks, both))
}

/// The tasks of a diff, sorted by how their two sides compare.
struct Sorted {
    /// Tasks every run of which, on both sides, ends the same.
    same: usize,
    /// Tasks one run a side ends differently, each listed.
    different: Vec<String>,
    /// Tasks a side ran several times, not all ending the same, each listed.
    several: Vec<String>,
    /// Tasks only side A asked, each listed.
    only_a: Vec<String>,
    /// Tasks only side B asked, each listed.
    only_b: Vec<String>,
}

/// `tasks` sorted by how their sides compare, each quoted as `quote` says.
fn sort(plane: &PlaneHandle<'_>, tasks: &Tasks, quote: Quote) -> Result<Sorted> {
    let mut paths = Paths::new(plane);
    let mut sorted = Sorted {
        same: 0,
        different: Vec::new(),
        several: Vec::new(),
        only_a: Vec::new(),
        only_b: Vec::new(),
    };
    for (task, (left, right)) in tasks {
        let Some(node) = plane.node(*task)? else {
            continue;
        };
        let key = node.external_key.clone().unwrap_or_default();
        let shown = task_line(&text(&node, "text"), quote);
        match (left.len(), right.len()) {
            (0, _) => sorted
                .only_b
                .push(format!("  {key} · {}\n    {shown}\n", keys(right))),
            (_, 0) => sorted
                .only_a
                .push(format!("  {key} · {}\n    {shown}\n", keys(left))),
            _ => {
                let endings: AHashSet<Option<NodeId>> =
                    left.iter().chain(right).map(|(_, e)| *e).collect();
                if endings.len() == 1 {
                    sorted.same += 1;
                } else if left.len() == 1 && right.len() == 1 {
                    let pa = paths.of_run(left[0].0.clone(), *task)?;
                    let pb = paths.of_run(right[0].0.clone(), *task)?;
                    let at = first_fork(plane, &[&pa, &pb], quote)?
                        .map(|f| format!(" · part at {}", f.at))
                        .unwrap_or_default();
                    sorted.different.push(format!(
                        "  {key} · A {}  B {}{at}\n    {shown}\n",
                        left[0].0, right[0].0
                    ));
                } else {
                    let ends =
                        |runs: &Runs| runs.iter().map(|(_, e)| *e).collect::<AHashSet<_>>().len();
                    sorted.several.push(format!(
                        "  {key} · A {}, {} ending(s) · B {}, {} ending(s)\n    {shown}\n",
                        keys(left),
                        ends(left),
                        keys(right),
                        ends(right)
                    ));
                }
            }
        }
    }

    Ok(sorted)
}

/// A side's runs of one task, the first few named.
fn keys(runs: &Runs) -> String {
    let named: Vec<&str> = runs
        .iter()
        .take(RUNS_NAMED)
        .map(|(k, _)| k.as_str())
        .collect();
    let more = runs.len().saturating_sub(RUNS_NAMED);
    format!(
        "{} run(s) [{}{}]",
        runs.len(),
        named.join(", "),
        if more > 0 {
            format!(" +{more}")
        } else {
            String::new()
        }
    )
}
