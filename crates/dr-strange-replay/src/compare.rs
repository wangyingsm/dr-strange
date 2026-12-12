//! `compare`: two sets of runs against each other — pass rate per check, the
//! distribution of step-signature trajectories, and calls and tokens — each
//! with a test that says whether the difference is decided.
//!
//! A side is a filter over `Run` properties, so any two groups of runs the
//! plane can tell apart can be compared; it never has to be labelled at import.

use std::collections::BTreeMap;

use ahash::AHashMap;
use dr_strange_core::{Database, Dir, NodeRecord, PlaneHandle, PropValue};

use crate::checks::CHECKS;
use crate::diverge::{Resolved, candidates, resolve};
use crate::error::{Error, Result};
use crate::fold::{OF, RunsPlane};
use crate::judge::{self, Calibration, JUDGED};
use crate::path::Paths;
use crate::runs::{headline, int, text};
use crate::sig::ANSWER;
use crate::stats::{self, ALPHA, MIN_BOOTSTRAP, Tally};

/// Trajectories listed before the rest are only counted.
const TRAJECTORIES_SHOWN: usize = 5;
/// Characters of one trajectory shown.
const TRAJECTORY_CHARS: usize = 100;
/// Characters of the step that tells look-alike trajectories apart.
const STEP_CHARS: usize = 80;
/// The bootstrap seed, fixed so a report reads the same each time it is asked.
const SEED: u64 = 0x5eed;

/// One side of a comparison: `key=value` filters over `Run` properties, joined
/// by `,`; `since=`/`until=` bound `started`; `rev=` names the commit a run's
/// code was exactly, and `base=` the one it was made on, uncommitted changes
/// included, each as the history resolves it ([`Selector::resolved`]);
/// `dirty=true` keeps the runs made on uncommitted code. Empty selects every run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    written: String,
    filters: Vec<Filter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Filter {
    Is(String, String),
    Since(String),
    Until(String),
    Rev(String),
    Base(String),
    Dirty(bool),
}

impl Selector {
    /// Parses a selector, refusing a filter without `=`.
    pub fn parse(written: &str) -> Result<Self> {
        let mut filters = Vec::new();
        for part in written.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let Some((key, value)) = part.split_once('=') else {
                return Err(Error::Selector(format!(
                    "`{part}` in `{written}` is not `key=value`"
                )));
            };
            let (key, value) = (key.trim(), value.trim().to_string());
            filters.push(match key {
                "since" => Filter::Since(value),
                "until" => Filter::Until(value),
                "rev" => Filter::Rev(value),
                "base" => Filter::Base(value),
                "dirty" => Filter::Dirty(match value.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(Error::Selector(format!(
                            "`dirty={value}` in `{written}`: write `dirty=true` or `dirty=false`"
                        )));
                    }
                }),
                _ => Filter::Is(key.to_string(), value),
            });
        }
        Ok(Self {
            written: written.trim().to_string(),
            filters,
        })
    }

    fn admits(&self, run: &NodeRecord) -> bool {
        self.filters.iter().all(|f| match f {
            Filter::Is(key, value) => match run.properties.get(key).map(|p| &p.value) {
                Some(PropValue::Str(s)) => s == value,
                Some(PropValue::Int(n)) => n.to_string() == *value,
                _ => false,
            },
            Filter::Since(at) => text(run, "started") >= *at,
            Filter::Until(at) => text(run, "started") < *at,
            Filter::Rev(sha) => text(run, "rev").starts_with(sha.as_str()),
            Filter::Base(sha) => text(run, "base").starts_with(sha.as_str()),
            Filter::Dirty(dirty) => {
                *dirty == (text(run, "rev").is_empty() && !text(run, "base").is_empty())
            }
        })
    }

    /// The selector with each `rev=` and `base=` resolved to the commit it names in the
    /// history beside `plane`.
    pub fn resolved(mut self, db: &Database, plane: &RunsPlane) -> Result<Self> {
        for filter in &mut self.filters {
            if let Filter::Rev(written) | Filter::Base(written) = filter {
                *written = crate::rev::resolve(db, plane, written)?;
            }
        }
        Ok(self)
    }

    fn label(&self) -> &str {
        if self.written.is_empty() {
            "every run"
        } else {
            &self.written
        }
    }
}

/// What `compare` reads of one run.
struct Sample {
    key: String,
    checks: BTreeMap<String, bool>,
    trajectory: String,
    calls: f64,
    input: f64,
    output: f64,
}

/// Compares the runs `a` selects with the runs `b` selects, within the task
/// `task` names when one is given.
pub fn compare(
    plane: &PlaneHandle<'_>,
    a: &Selector,
    b: &Selector,
    task: Option<&str>,
) -> Result<String> {
    let name = plane.name()?;
    let task = match task {
        None => None,
        Some(asked) => match resolve(plane, asked)? {
            Resolved::One(node) => Some(node),
            Resolved::Many(nodes) => return Ok(candidates(&name, asked, &nodes, "compare")),
            Resolved::None => {
                return Ok(format!(
                    "`{name}`: no task matches `{asked}`\nnext: `runs` lists every task with its key\n"
                ));
            }
        },
    };
    let judges = judge::calibrations(plane)?;
    let samples = samples(plane, task.as_ref().map(|t| t.id), &judges)?;
    let side = |s: &Selector| -> Vec<&Sample> {
        samples
            .iter()
            .filter(|(run, _)| s.admits(run))
            .map(|(_, x)| x)
            .collect()
    };
    let (left, right) = (side(a), side(b));

    let mut out = format!("`{name}` · compare");
    if let Some(task) = &task {
        out.push_str(&format!(
            " · {}\n  {}",
            task.external_key.as_deref().unwrap_or_default(),
            headline(&text(task, "text"))
        ));
    }
    out.push_str(&format!(
        "\n  A: {} · {} run(s)\n  B: {} · {} run(s)\n",
        a.label(),
        left.len(),
        b.label(),
        right.len()
    ));
    let shared = left
        .iter()
        .filter(|x| right.iter().any(|y| y.key == x.key))
        .count();
    if shared > 0 {
        out.push_str(&format!("  {shared} run(s) are on both sides\n"));
    }
    if left.is_empty() || right.is_empty() {
        out.push_str("\none side has no runs: nothing to compare\nnext: `runs` lists the runs and their properties\n");
        return Ok(out);
    }
    out.push_str(&checks_section(&left, &right));
    out.push_str(&unused_judges(&judges));
    out.push_str(&trajectories_section(&left, &right));
    out.push_str(&costs_section(&left, &right));
    out.push_str(&format!(
        "\ndecided at p < {ALPHA}; a bootstrap interval decides when it leaves out 0\nnext: `diverge <task>` shows where the runs of one task split\n"
    ));
    Ok(out)
}

/// Every run, with what `compare` reads of it, narrowed to one task if given.
fn samples(
    plane: &PlaneHandle<'_>,
    task: Option<dr_strange_core::NodeId>,
    judges: &BTreeMap<String, Calibration>,
) -> Result<Vec<(NodeRecord, Sample)>> {
    let mut paths = Paths::new(plane);
    let mut out = Vec::new();
    for run in plane.query().scan_label("Run").nodes()? {
        let Some(of) = plane
            .neighbors(run.id, Dir::Out, Some(OF))?
            .first()
            .copied()
        else {
            continue;
        };
        if task.is_some_and(|t| t != of.node) {
            continue;
        }
        let key = run.external_key.clone().unwrap_or_default();
        let path = paths.of_run(key.clone(), of.node)?;
        let mut steps = Vec::new();
        for hop in &path.hops {
            if let Some(edge) = plane.edge(*hop)?
                && let Some(PropValue::Str(sig)) = edge.properties.get("sig").map(|p| &p.value)
            {
                steps.push(sig.clone());
            }
        }
        let mut checks: BTreeMap<String, bool> =
            serde_json::from_str(&text(&run, CHECKS)).unwrap_or_default();
        let judged: BTreeMap<String, bool> =
            serde_json::from_str(&text(&run, JUDGED)).unwrap_or_default();
        for (name, pass) in judged {
            if judges.get(&name).is_some_and(|c| c.calibrated) {
                checks.insert(format!("{name} (judge)"), pass);
            }
        }
        let input = int(&run, "input_tokens")
            + int(&run, "cache_read_tokens")
            + int(&run, "cache_write_tokens");
        let sample = Sample {
            key,
            checks,
            trajectory: steps.join(" → "),
            calls: int(&run, "calls") as f64,
            input: input as f64,
            output: int(&run, "output_tokens") as f64,
        };
        out.push((run, sample));
    }
    Ok(out)
}

fn checks_section(left: &[&Sample], right: &[&Sample]) -> String {
    let mut names: Vec<&String> = left
        .iter()
        .chain(right)
        .flat_map(|s| s.checks.keys())
        .collect();
    names.sort();
    names.dedup();
    let mut out = String::from("\nchecks (Fisher exact, two-sided)\n");
    if names.is_empty() {
        out.push_str(
            "  no run has been checked: add a [[replay.check]] and run `replay check --apply`\n",
        );
        return out;
    }
    let tally = |side: &[&Sample], name: &str| {
        let judged: Vec<bool> = side
            .iter()
            .filter_map(|s| s.checks.get(name).copied())
            .collect();
        Tally {
            passed: judged.iter().filter(|&&p| p).count() as u64,
            runs: judged.len() as u64,
        }
    };
    for name in names {
        let (ta, tb) = (tally(left, name), tally(right, name));
        let p = stats::fisher_exact(ta, tb);
        out.push_str(&format!(
            "  {name}  A {}  B {}  p={p:.3}  ",
            rate(ta),
            rate(tb)
        ));
        out.push_str(&match (ta.rate(), tb.rate()) {
            (Some(ra), Some(rb)) if p < ALPHA => format!(
                "decided: B {}\n",
                if rb > ra {
                    "passes more"
                } else {
                    "passes less"
                }
            ),
            (Some(ra), Some(rb)) => match stats::runs_needed(ra, rb) {
                Some(n) => {
                    format!("undecided: about {n} run(s) a side would tell these rates apart\n")
                }
                None => "undecided: the rates are equal\n".to_string(),
            },
            _ => "undecided: one side has no run judged by it\n".to_string(),
        });
    }
    out
}

/// The judges whose verdicts were left out, and why.
fn unused_judges(judges: &BTreeMap<String, Calibration>) -> String {
    let mut out = String::new();
    for (name, c) in judges.iter().filter(|(_, c)| !c.calibrated) {
        out.push_str(&format!("  {name} (judge) not used: {}\n", c.render()));
    }
    out
}

fn rate(t: Tally) -> String {
    match t.rate() {
        Some(r) => format!("{}/{} {:.0}%", t.passed, t.runs, r * 100.0),
        None => "0/0".to_string(),
    }
}

fn trajectories_section(left: &[&Sample], right: &[&Sample]) -> String {
    let mut counts: AHashMap<&str, (u64, u64)> = AHashMap::new();
    for s in left {
        counts.entry(&s.trajectory).or_default().0 += 1;
    }
    for s in right {
        counts.entry(&s.trajectory).or_default().1 += 1;
    }
    let tested = counts.len() as f64;
    let mut rows: Vec<(&str, u64, u64, f64)> = counts
        .into_iter()
        .map(|(t, (ca, cb))| {
            let p = stats::fisher_exact(
                Tally {
                    passed: ca,
                    runs: left.len() as u64,
                },
                Tally {
                    passed: cb,
                    runs: right.len() as u64,
                },
            );
            (t, ca, cb, (p * tested).min(1.0))
        })
        .collect();
    rows.sort_by(|x, y| {
        x.3.total_cmp(&y.3)
            .then((y.1 + y.2).cmp(&(x.1 + x.2)))
            .then(x.0.cmp(y.0))
    });
    let mut out = format!(
        "\ntrajectories: {} distinct, by the tools each answer called (Fisher, Bonferroni over {})\n",
        rows.len(),
        rows.len()
    );
    let all: Vec<&str> = rows.iter().map(|r| r.0).collect();
    for (t, ca, cb, p) in rows.iter().take(TRAJECTORIES_SHOWN) {
        out.push_str(&format!(
            "  A {ca:>3}  B {cb:>3}  p={p:.3}{}  {}\n",
            if *p < ALPHA { " decided" } else { "" },
            shape(t)
        ));
        if let Some((at, step)) = told_apart(t, &all) {
            out.push_str(&format!(
                "            differs at step {at}: {}\n",
                cut(step, STEP_CHARS)
            ));
        }
    }
    if rows.len() > TRAJECTORIES_SHOWN {
        out.push_str(&format!("  … {} more\n", rows.len() - TRAJECTORIES_SHOWN));
    }
    out
}

/// For a trajectory whose shape another one shares, the earliest step (from 1)
/// where it differs from one of them, and its signature there.
fn told_apart<'t>(trajectory: &'t str, all: &[&str]) -> Option<(usize, &'t str)> {
    let mine: Vec<&str> = trajectory.split(" → ").collect();
    all.iter()
        .filter(|other| **other != trajectory && shape(other) == shape(trajectory))
        .filter_map(|other| {
            let theirs: Vec<&str> = other.split(" → ").collect();
            (0..mine.len()).find(|&i| theirs.get(i) != Some(&mine[i]))
        })
        .min()
        .map(|i| (i + 1, mine[i]))
}

fn cut(text: &str, chars: usize) -> String {
    if text.chars().count() > chars {
        let head: String = text.chars().take(chars).collect();
        format!("{head}…")
    } else {
        text.to_string()
    }
}

/// A trajectory as the tool names of each step, cut to fit one line.
fn shape(trajectory: &str) -> String {
    if trajectory.is_empty() {
        return "(no answer)".to_string();
    }
    let steps: Vec<String> = trajectory
        .split(" → ")
        .map(|step| {
            if step == ANSWER {
                return ANSWER.to_string();
            }
            step.split(" · ")
                .map(|call| call.split_once('(').map_or(call, |(name, _)| name))
                .collect::<Vec<_>>()
                .join("+")
        })
        .collect();
    cut(&steps.join(" → "), TRAJECTORY_CHARS)
}

/// Reads one number off a run.
type Metric = fn(&Sample) -> f64;

fn costs_section(left: &[&Sample], right: &[&Sample]) -> String {
    let mut out = String::from("\ncosts (mean; 95% bootstrap interval of B − A)\n");
    let metrics: [(&str, Metric); 3] = [
        ("model calls", |s| s.calls),
        ("input tokens", |s| s.input),
        ("output tokens", |s| s.output),
    ];
    for (i, (name, get)) in metrics.into_iter().enumerate() {
        let a: Vec<f64> = left.iter().map(|s| get(s)).collect();
        let b: Vec<f64> = right.iter().map(|s| get(s)).collect();
        let (Some(ma), Some(mb)) = (stats::mean(&a), stats::mean(&b)) else {
            continue;
        };
        out.push_str(&format!(
            "  {name}  A {ma:.1}  B {mb:.1}  B − A {:+.1}  ",
            mb - ma
        ));
        out.push_str(&match stats::bootstrap_mean_diff(&a, &b, SEED + i as u64) {
            Some(iv) => format!(
                "[{:+.1}, {:+.1}]  {}\n",
                iv.low,
                iv.high,
                if iv.excludes_zero() {
                    "decided"
                } else {
                    "undecided"
                }
            ),
            None => format!("undecided: an interval needs {MIN_BOOTSTRAP} runs a side\n"),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selector_reads_equalities_and_time_bounds_and_refuses_a_bare_word() {
        let s = Selector::parse(" model=m1 , since=2026-12-01,until=2026-12-02").unwrap();
        assert_eq!(
            s.filters,
            [
                Filter::Is("model".into(), "m1".into()),
                Filter::Since("2026-12-01".into()),
                Filter::Until("2026-12-02".into()),
            ]
        );
        assert_eq!(Selector::parse("").unwrap().label(), "every run");
        let err = Selector::parse("model=m1,fast").unwrap_err().to_string();
        assert!(err.contains("`fast`"), "{err}");
    }

    #[test]
    fn a_trajectory_is_shown_by_its_tool_names() {
        assert_eq!(
            shape(r#"Bash({"command":"ls"}) → Read({"p":"a"}) · Read({"p":"b"}) → answer"#),
            "Bash → Read+Read → answer"
        );
        assert_eq!(shape(""), "(no answer)");
        let long = vec![r#"Bash({"x":1})"#; 40].join(" → ");
        assert!(shape(&long).ends_with('…'));
    }

    #[test]
    fn look_alike_trajectories_are_told_apart_at_their_first_different_step() {
        let one = r#"Bash({"c":"ls"}) → Read({"p":"a"}) → answer"#;
        let two = r#"Bash({"c":"ls"}) → Read({"p":"b"}) → answer"#;
        let other = r#"Grep({"q":"x"}) → answer"#;
        let all = [one, two, other];
        assert_eq!(told_apart(one, &all), Some((2, r#"Read({"p":"a"})"#)));
        assert_eq!(told_apart(two, &all), Some((2, r#"Read({"p":"b"})"#)));
        assert_eq!(told_apart(other, &all), None, "no other has its shape");
    }
}
