//! `compare`: two sets of runs against each other — pass rate per check, the
//! distribution of step-signature trajectories, and calls and tokens — each
//! with a test that says whether the difference is decided.
//!
//! A side is a filter over `Run` properties, so any two groups of runs the
//! plane can tell apart can be compared; it never has to be labelled at import.

use std::collections::BTreeMap;

use ahash::AHashMap;
use dr_strange_core::{Database, Dir, NodeRecord, PlaneHandle, PropValue};
use serde::Serialize;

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
/// Marks a judge's verdicts among a run's checks.
const JUDGE_SUFFIX: &str = " (judge)";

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

/// A comparison as data: what `compare` renders, and what the web UI draws.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comparison {
    /// The runs plane.
    pub plane: String,
    /// The task the runs were narrowed to, when one was named.
    pub task: Option<TaskShown>,
    /// Side A.
    pub a: SideShown,
    /// Side B.
    pub b: SideShown,
    /// Runs on both sides.
    pub shared: usize,
    /// One row per check and calibrated judge; empty when a side has no runs.
    pub checks: Vec<CheckRow>,
    /// Judges left out because they are not calibrated.
    pub unused_judges: Vec<UnusedJudge>,
    /// Distinct trajectories across both sides.
    pub distinct: usize,
    /// The trajectories that differ most, at most five.
    pub trajectories: Vec<TrajectoryRow>,
    /// Model calls and tokens.
    pub costs: Vec<CostRow>,
    /// The significance level a difference is decided at.
    pub alpha: f64,
}

/// The task a comparison was narrowed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskShown {
    /// Its key.
    pub key: String,
    /// The first line of its text.
    pub text: String,
}

/// One side of a comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SideShown {
    /// The selector as written; empty for every run.
    pub selector: String,
    /// The runs it selected.
    pub runs: usize,
}

/// One check's, or one calibrated judge's, pass rates on both sides.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckRow {
    /// The check's or judge's name.
    pub name: String,
    /// Whether it is a judge.
    pub judge: bool,
    /// Side A's tally.
    pub a: Tally,
    /// Side B's tally.
    pub b: Tally,
    /// Fisher's exact test, two-sided.
    pub p: f64,
    /// Whether `p` is under the significance level.
    pub decided: bool,
    /// What the numbers say, in words.
    pub verdict: String,
}

/// A judge left out of the checks, with its calibration.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnusedJudge {
    /// The judge's name.
    pub name: String,
    /// Why it is not trusted yet.
    pub calibration: Calibration,
}

/// How often each side took one trajectory.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrajectoryRow {
    /// The tool names of each step, cut to one line.
    pub shape: String,
    /// Runs of side A that took it.
    pub a: u64,
    /// Runs of side B that took it.
    pub b: u64,
    /// Fisher's exact test, Bonferroni-corrected over the trajectories tested.
    pub p: f64,
    /// Whether `p` is under the significance level.
    pub decided: bool,
    /// For a trajectory sharing another's shape, the first step (from 1) it differs at.
    pub differs_at: Option<usize>,
    /// Its signature at that step.
    pub step: Option<String>,
}

/// One cost's means on both sides, and the interval of their difference.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CostRow {
    /// What is measured.
    pub metric: String,
    /// Side A's mean.
    pub a: f64,
    /// Side B's mean.
    pub b: f64,
    /// The 95% bootstrap interval of B − A; none with too few runs a side.
    pub interval: Option<(f64, f64)>,
    /// Whether the interval leaves out zero.
    pub decided: bool,
}

/// What `compare` found: a comparison, or a note saying why there is none.
#[derive(Debug, Clone, PartialEq)]
pub enum Compared {
    /// The two sides compared.
    Report(Box<Comparison>),
    /// The task named matched none, or several.
    Note(String),
}

/// Compares the runs `a` selects with the runs `b` selects, within the task
/// `task` names when one is given, as text.
pub fn compare(
    plane: &PlaneHandle<'_>,
    a: &Selector,
    b: &Selector,
    task: Option<&str>,
) -> Result<String> {
    Ok(match comparison(plane, a, b, task)? {
        Compared::Report(c) => c.render(),
        Compared::Note(note) => note,
    })
}

/// [`compare`] as data.
pub fn comparison(
    plane: &PlaneHandle<'_>,
    a: &Selector,
    b: &Selector,
    task: Option<&str>,
) -> Result<Compared> {
    let name = plane.name()?;
    let task = match task {
        None => None,
        Some(asked) => match resolve(plane, asked)? {
            Resolved::One(node) => Some(node),
            Resolved::Many(nodes) => {
                return Ok(Compared::Note(candidates(&name, asked, &nodes, "compare")));
            }
            Resolved::None => {
                return Ok(Compared::Note(format!(
                    "`{name}`: no task matches `{asked}`\nnext: `runs` lists every task with its key\n"
                )));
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
    let shared = left
        .iter()
        .filter(|x| right.iter().any(|y| y.key == x.key))
        .count();
    let mut out = Comparison {
        plane: name,
        task: task.as_ref().map(|t| TaskShown {
            key: t.external_key.clone().unwrap_or_default(),
            text: headline(&text(t, "text")),
        }),
        a: SideShown {
            selector: a.written.clone(),
            runs: left.len(),
        },
        b: SideShown {
            selector: b.written.clone(),
            runs: right.len(),
        },
        shared,
        checks: Vec::new(),
        unused_judges: Vec::new(),
        distinct: 0,
        trajectories: Vec::new(),
        costs: Vec::new(),
        alpha: ALPHA,
    };
    if left.is_empty() || right.is_empty() {
        return Ok(Compared::Report(Box::new(out)));
    }
    out.checks = check_rows(&left, &right);
    out.unused_judges = judges
        .into_iter()
        .filter(|(_, c)| !c.calibrated)
        .map(|(name, calibration)| UnusedJudge { name, calibration })
        .collect();
    (out.distinct, out.trajectories) = trajectory_rows(&left, &right);
    out.costs = cost_rows(&left, &right);
    Ok(Compared::Report(Box::new(out)))
}

impl Comparison {
    /// The comparison as text for a person.
    pub fn render(&self) -> String {
        let label = |s: &SideShown| {
            if s.selector.is_empty() {
                "every run".to_string()
            } else {
                s.selector.clone()
            }
        };
        let mut out = format!("`{}` · compare", self.plane);
        if let Some(task) = &self.task {
            out.push_str(&format!(" · {}\n  {}", task.key, task.text));
        }
        out.push_str(&format!(
            "\n  A: {} · {} run(s)\n  B: {} · {} run(s)\n",
            label(&self.a),
            self.a.runs,
            label(&self.b),
            self.b.runs
        ));
        if self.shared > 0 {
            out.push_str(&format!("  {} run(s) are on both sides\n", self.shared));
        }
        if self.a.runs == 0 || self.b.runs == 0 {
            out.push_str("\none side has no runs: nothing to compare\nnext: `runs` lists the runs and their properties\n");
            return out;
        }
        out.push_str("\nchecks (Fisher exact, two-sided)\n");
        if self.checks.is_empty() {
            out.push_str(
                "  no run has been checked: add a [[replay.check]] and run `replay check --apply`\n",
            );
        }
        for row in &self.checks {
            out.push_str(&format!(
                "  {}{}  A {}  B {}  p={:.3}  {}\n",
                row.name,
                if row.judge { JUDGE_SUFFIX } else { "" },
                rate(row.a),
                rate(row.b),
                row.p,
                row.verdict
            ));
        }
        for j in &self.unused_judges {
            out.push_str(&format!(
                "  {}{JUDGE_SUFFIX} not used: {}\n",
                j.name,
                j.calibration.render()
            ));
        }
        out.push_str(&format!(
            "\ntrajectories: {} distinct, by the tools each answer called (Fisher, Bonferroni over {})\n",
            self.distinct, self.distinct
        ));
        for row in &self.trajectories {
            out.push_str(&format!(
                "  A {:>3}  B {:>3}  p={:.3}{}  {}\n",
                row.a,
                row.b,
                row.p,
                if row.decided { " decided" } else { "" },
                row.shape
            ));
            if let (Some(at), Some(step)) = (row.differs_at, &row.step) {
                out.push_str(&format!("            differs at step {at}: {step}\n"));
            }
        }
        if self.distinct > self.trajectories.len() {
            out.push_str(&format!(
                "  … {} more\n",
                self.distinct - self.trajectories.len()
            ));
        }
        out.push_str("\ncosts (mean; 95% bootstrap interval of B − A)\n");
        for row in &self.costs {
            out.push_str(&format!(
                "  {}  A {:.1}  B {:.1}  B − A {:+.1}  ",
                row.metric,
                row.a,
                row.b,
                row.b - row.a
            ));
            out.push_str(&match row.interval {
                Some((low, high)) => format!(
                    "[{low:+.1}, {high:+.1}]  {}\n",
                    if row.decided { "decided" } else { "undecided" }
                ),
                None => format!("undecided: an interval needs {MIN_BOOTSTRAP} runs a side\n"),
            });
        }
        out.push_str(&format!(
            "\ndecided at p < {}; a bootstrap interval decides when it leaves out 0\nnext: `diverge <task>` shows where the runs of one task split\n",
            self.alpha
        ));
        out
    }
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
                checks.insert(format!("{name}{JUDGE_SUFFIX}"), pass);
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

fn check_rows(left: &[&Sample], right: &[&Sample]) -> Vec<CheckRow> {
    let mut names: Vec<&String> = left
        .iter()
        .chain(right)
        .flat_map(|s| s.checks.keys())
        .collect();
    names.sort();
    names.dedup();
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
    names
        .into_iter()
        .map(|name| {
            let (ta, tb) = (tally(left, name), tally(right, name));
            let p = stats::fisher_exact(ta, tb);
            let verdict = match (ta.rate(), tb.rate()) {
                (Some(ra), Some(rb)) if p < ALPHA => format!(
                    "decided: B {}",
                    if rb > ra {
                        "passes more"
                    } else {
                        "passes less"
                    }
                ),
                (Some(ra), Some(rb)) => match stats::runs_needed(ra, rb) {
                    Some(n) => {
                        format!("undecided: about {n} run(s) a side would tell these rates apart")
                    }
                    None => "undecided: the rates are equal".to_string(),
                },
                _ => "undecided: one side has no run judged by it".to_string(),
            };
            let (shown, judge) = match name.strip_suffix(JUDGE_SUFFIX) {
                Some(bare) => (bare.to_string(), true),
                None => (name.clone(), false),
            };
            CheckRow {
                name: shown,
                judge,
                a: ta,
                b: tb,
                p,
                decided: p < ALPHA,
                verdict,
            }
        })
        .collect()
}

fn rate(t: Tally) -> String {
    match t.rate() {
        Some(r) => format!("{}/{} {:.0}%", t.passed, t.runs, r * 100.0),
        None => "0/0".to_string(),
    }
}

fn trajectory_rows(left: &[&Sample], right: &[&Sample]) -> (usize, Vec<TrajectoryRow>) {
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
    let all: Vec<&str> = rows.iter().map(|r| r.0).collect();
    let shown = rows
        .iter()
        .take(TRAJECTORIES_SHOWN)
        .map(|(t, ca, cb, p)| {
            let apart = told_apart(t, &all);
            TrajectoryRow {
                shape: shape(t),
                a: *ca,
                b: *cb,
                p: *p,
                decided: *p < ALPHA,
                differs_at: apart.map(|(at, _)| at),
                step: apart.map(|(_, step)| cut(step, STEP_CHARS)),
            }
        })
        .collect();
    (rows.len(), shown)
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

fn cost_rows(left: &[&Sample], right: &[&Sample]) -> Vec<CostRow> {
    let metrics: [(&str, Metric); 3] = [
        ("model calls", |s| s.calls),
        ("input tokens", |s| s.input),
        ("output tokens", |s| s.output),
    ];
    let mut out = Vec::new();
    for (i, (name, get)) in metrics.into_iter().enumerate() {
        let a: Vec<f64> = left.iter().map(|s| get(s)).collect();
        let b: Vec<f64> = right.iter().map(|s| get(s)).collect();
        let (Some(ma), Some(mb)) = (stats::mean(&a), stats::mean(&b)) else {
            continue;
        };
        let interval = stats::bootstrap_mean_diff(&a, &b, SEED + i as u64);
        out.push(CostRow {
            metric: name.to_string(),
            a: ma,
            b: mb,
            interval: interval.map(|iv| (iv.low, iv.high)),
            decided: interval.is_some_and(|iv| iv.excludes_zero()),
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
        assert!(
            Selector::parse("").unwrap().filters.is_empty(),
            "empty is every run"
        );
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
