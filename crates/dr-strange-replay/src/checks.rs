//! Checks: the user's assertions over a finished run (`[[replay.check]]`), or,
//! when there are none, the built-in [`outcome`](crate::outcome) check.
//!
//! A run is judged from the plane, along its own path, so changing a check and
//! running it again reaches every run already imported. Each run's verdicts
//! are stored on its `Run` node as `checks`, a JSON object of name to pass.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use ahash::AHashSet;
use dr_strange_core::{Database, PlaneHandle, PropDesc, PropValue};
use regex::Regex;
use serde_json::Value;

use crate::config::CheckRule;
use crate::error::{Error, Result};
use crate::fold::{Mode, RunsPlane};
use crate::outcome::{self, OUTCOME};
use crate::path::{Path, Paths};
use crate::runs::text;

/// The `Run` property each run's verdicts are stored under.
pub const CHECKS: &str = "checks";

/// A number as written in prose: optional thousands separators, optional decimals.
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?\b").expect("valid"));

/// The checks a run is judged by, compiled.
#[derive(Debug, Clone, Default)]
pub struct Checks(Vec<Check>);

#[derive(Debug, Clone)]
struct Check {
    name: String,
    test: Test,
}

#[derive(Debug, Clone)]
enum Test {
    FinalMatches(Regex),
    GroundedNumbers,
    Outcome,
}

/// A run's verdicts: check name to whether it passed.
pub type Verdicts = BTreeMap<String, bool>;

impl Checks {
    /// Compiles `[[replay.check]]`, leaving out a check left empty, and falls back
    /// to the `outcome` check when none is left; refuses a check with no name, a
    /// name used twice, or other than exactly one assertion.
    pub fn new(rules: &[CheckRule]) -> Result<Self> {
        let mut seen = AHashSet::new();
        let mut checks = Vec::new();
        for rule in rules.iter().filter(|r| !r.is_empty()) {
            let refuse = |what: &str| Error::Check {
                name: rule.name.clone(),
                what: what.to_string(),
            };
            if rule.name.is_empty() {
                return Err(refuse("a check needs a `name`"));
            }
            if !seen.insert(rule.name.as_str()) {
                return Err(refuse("the name is used by an earlier check"));
            }
            let test = match (&rule.final_matches, rule.grounded_numbers) {
                (Some(pattern), false) => {
                    Test::FinalMatches(Regex::new(pattern).map_err(|e| refuse(&e.to_string()))?)
                }
                (None, true) => Test::GroundedNumbers,
                _ => {
                    return Err(refuse(
                        "give exactly one of `final_matches` and `grounded_numbers = true`",
                    ));
                }
            };
            checks.push(Check {
                name: rule.name.clone(),
                test,
            });
        }
        if checks.is_empty() {
            checks.push(Check {
                name: OUTCOME.to_string(),
                test: Test::Outcome,
            });
        }
        Ok(Self(checks))
    }

    /// Whether no check is configured, so runs get the `outcome` check alone.
    pub fn is_default(&self) -> bool {
        matches!(
            self.0.as_slice(),
            [Check {
                test: Test::Outcome,
                ..
            }]
        )
    }

    /// Every check's verdict on one run.
    pub fn judge(&self, run: &Transcript) -> Verdicts {
        self.0
            .iter()
            .map(|c| {
                let pass = match &c.test {
                    Test::FinalMatches(re) => re.is_match(&run.answer),
                    Test::GroundedNumbers => run.grounded(),
                    Test::Outcome => outcome::passed(&run.answer),
                };
                (c.name.clone(), pass)
            })
            .collect()
    }
}

/// What a run said, as checks read it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transcript {
    /// The text of the run's last answer.
    pub answer: String,
    /// Text the run was given: what the user said and every tool result.
    pub grounds: Vec<String>,
}

impl Transcript {
    /// Reads a run's messages along its path.
    pub(crate) fn of(plane: &PlaneHandle<'_>, path: &Path) -> Result<Self> {
        let mut out = Transcript::default();
        for id in path.nodes.iter().skip(2) {
            let Some(node) = plane.node(*id)? else {
                continue;
            };
            let blocks: Vec<Value> =
                serde_json::from_str(&text(&node, "content")).unwrap_or_default();
            let field = |b: &Value, kind: &str, key: &str| {
                (b.get("type").and_then(Value::as_str) == Some(kind))
                    .then(|| b.get(key).and_then(Value::as_str).map(str::to_string))
                    .flatten()
            };
            if text(&node, "role") == "assistant" {
                let said: Vec<String> = blocks
                    .iter()
                    .filter_map(|b| field(b, "text", "text"))
                    .collect();
                if !said.is_empty() {
                    out.answer = said.join("\n");
                }
            } else {
                out.grounds.extend(blocks.iter().filter_map(|b| {
                    field(b, "text", "text").or_else(|| field(b, "tool_result", "content"))
                }));
            }
        }
        Ok(out)
    }

    /// Whether every number in the answer appears somewhere in the grounds.
    fn grounded(&self) -> bool {
        let known: AHashSet<String> = self.grounds.iter().flat_map(|g| numbers(g)).collect();
        numbers(&self.answer).all(|n| known.contains(&n))
    }
}

/// Every number in `text`, written one way: no separators, no trailing zeros.
fn numbers(text: &str) -> impl Iterator<Item = String> + '_ {
    NUMBER.find_iter(text).map(|m| {
        let n = m.as_str().replace(',', "");
        if n.contains('.') {
            n.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            n
        }
    })
}

/// What judging a plane's runs found, or would write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    /// Whether the verdicts were written.
    pub mode: Mode,
    /// Runs judged.
    pub runs: usize,
    /// Replayed runs left unjudged.
    pub replays: usize,
    /// Runs whose stored verdicts differ from these.
    pub changed: usize,
    /// Per check, in name order: runs that passed it.
    pub passed: Vec<(String, usize)>,
    /// Whether no check is configured, so the `outcome` check was used.
    pub default: bool,
}

impl Checked {
    /// A report for a person.
    pub fn render(&self, plane: &RunsPlane) -> String {
        let mut out = format!(
            "{} run(s) judged in `{}`, {} with changed verdicts\n",
            self.runs,
            plane.as_str(),
            self.changed
        );
        if self.replays > 0 {
            out.push_str(&format!(
                "  {} replayed run(s) left out: served recorded answers, so not samples of the model\n",
                self.replays
            ));
        }
        if self.default {
            out.push_str(&format!(
                "no checks: `{OUTCOME}` reads each final answer for signs of failure or success, and passes one that shows neither\n"
            ));
        }
        for (name, passed) in &self.passed {
            out.push_str(&format!("  {name}: {passed}/{} passed\n", self.runs));
        }
        if self.mode == Mode::Preview && self.changed > 0 {
            out.push_str("dry run: nothing written; pass --apply to write\n");
        }
        out
    }
}

/// Judges every live run in `plane` and, on apply, stores the verdicts on each
/// run; a replayed run is counted and left unjudged.
pub fn check(db: &Database, plane: &RunsPlane, checks: &Checks, mode: Mode) -> Result<Checked> {
    let handle = plane.open(db)?;
    let mut paths = Paths::new(&handle);
    let mut tally: BTreeMap<String, usize> = BTreeMap::new();
    let mut writes = Vec::new();
    let (mut runs, mut replays) = (0, 0);
    for task in handle.query().scan_label("Task").nodes()? {
        for path in paths.of_task(task.id)? {
            let Some(run) = handle.node_by_key(&path.run)? else {
                continue;
            };
            if crate::path::replayed(&handle, &run, &path)? {
                replays += 1;
                continue;
            }
            let verdicts = checks.judge(&Transcript::of(&handle, &path)?);
            runs += 1;
            for (name, pass) in &verdicts {
                *tally.entry(name.clone()).or_default() += usize::from(*pass);
            }
            let json = serde_json::to_string(&verdicts).unwrap_or_default();
            if text(&run, CHECKS) != json {
                writes.push((run.id, json));
            }
        }
    }
    let checked = Checked {
        mode,
        runs,
        replays,
        changed: writes.len(),
        passed: tally.into_iter().collect(),
        default: checks.is_default(),
    };
    if mode == Mode::Apply && !writes.is_empty() {
        let mut txn = handle.write()?;
        for (id, json) in writes {
            txn.set_prop(id, CHECKS, PropDesc::new(PropValue::Str(json)))?;
        }
        txn.commit()?;
    }
    Ok(checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &str, final_matches: Option<&str>, grounded_numbers: bool) -> CheckRule {
        CheckRule {
            name: name.into(),
            final_matches: final_matches.map(str::to_string),
            grounded_numbers,
        }
    }

    fn transcript(answer: &str, grounds: &[&str]) -> Transcript {
        Transcript {
            answer: answer.into(),
            grounds: grounds.iter().map(|g| g.to_string()).collect(),
        }
    }

    #[test]
    fn a_check_must_be_named_once_and_assert_exactly_one_thing() {
        let refused = |rules: &[CheckRule]| Checks::new(rules).unwrap_err().to_string();
        assert!(refused(&[rule("", Some("x"), false)]).contains("needs a `name`"));
        assert!(refused(&[rule("a", None, false)]).contains("exactly one"));
        assert!(refused(&[rule("a", Some("x"), true)]).contains("exactly one"));
        assert!(
            refused(&[rule("a", Some("x"), false), rule("a", None, true)])
                .contains("earlier check")
        );
        assert!(refused(&[rule("a", Some("("), false)]).starts_with("check `a`:"));
    }

    #[test]
    fn final_matches_reads_the_answer_alone() {
        let checks = Checks::new(&[rule("south", Some("(?i)south"), false)]).unwrap();
        let said = |answer, grounds: &[&str]| checks.judge(&transcript(answer, grounds))["south"];
        assert!(said("South leads.", &[]));
        assert!(!said("North leads.", &["south.csv"]));
    }

    #[test]
    fn grounded_numbers_finds_each_number_in_what_the_run_was_given() {
        let checks = Checks::new(&[rule("grounded", None, true)]).unwrap();
        let grounded =
            |answer, grounds: &[&str]| checks.judge(&transcript(answer, grounds))["grounded"];
        assert!(grounded(
            "Total: 1,234.50 over 3 regions",
            &["1234.5", "top 3"]
        ));
        assert!(
            !grounded("Total: 1,234.51", &["1234.5"]),
            "a number nobody gave"
        );
        assert!(grounded("No figures here.", &[]), "nothing to ground");
        assert!(
            grounded("call c0 then", &[]),
            "a digit inside a word is not a number"
        );
    }

    #[test]
    fn with_no_check_or_only_an_empty_one_the_outcome_check_is_used() {
        for rules in [vec![], vec![CheckRule::default()]] {
            let checks = Checks::new(&rules).unwrap();
            assert!(checks.is_default());
            let verdict = |answer| checks.judge(&transcript(answer, &[]));
            assert!(!verdict("The build failed.")[OUTCOME]);
            assert!(verdict("South leads.")[OUTCOME]);
        }
        let mine = Checks::new(&[CheckRule::default(), rule("south", Some("s"), false)]).unwrap();
        assert!(!mine.is_default());
        assert!(!mine.judge(&Transcript::default()).contains_key(OUTCOME));
    }
}
