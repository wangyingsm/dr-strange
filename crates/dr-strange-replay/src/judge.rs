//! The LLM tier: a model asked whether each run's outcome meets a rubric
//! (`[[replay.judge]]`).
//!
//! A verdict is cached on the run's last message, under the model and a hash
//! of the prompt it was asked with. A message is keyed by its content and its
//! parent, so one node is one conversation, and every run that ends there
//! shares its verdicts. A judge is trusted no further than it agrees with the
//! deterministic checks: its calibration against them is stored on the plane,
//! and `compare` uses its verdicts only once it is calibrated.

use std::collections::BTreeMap;

use ahash::{AHashMap, AHashSet};
use dr_strange_core::{Database, NodeId, PlaneHandle, PropDesc, PropValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::checks::{CHECKS, Transcript};
use crate::config::{CheckRule, JudgeRule};
use crate::error::{Error, Result};
use crate::fold::{Mode, RunsPlane};
use crate::outcome::OUTCOME;
use crate::path::Paths;
use crate::runs::text;

/// The `Run` property each run's judge verdicts are stored under: name to pass.
pub const JUDGED: &str = "judged";
/// The plane property each judge's calibration is stored under: name to [`Calibration`].
pub const CALIBRATION: &str = "judges";
/// The `Msg` property the cached samples are stored under.
const SAMPLES: &str = "verdicts";
/// Changes whenever the prompt's wording or limits do, so old samples are not reused.
const PROMPT_VERSION: &str = "judge-v1";
/// The most of each user turn or tool result put in front of the model.
const GROUND_CHARS: usize = 2_000;
/// The most of everything the run was given put in front of the model.
const GROUNDS_CHARS: usize = 20_000;

const SYSTEM: &str = "You judge whether an AI agent's run met a rubric. You are shown the task, \
what the agent was given (the user's turns and the tool results, oldest first) and its final \
answer. Judge the final answer against the rubric only. Reply with PASS or FAIL alone on the \
first line, then one sentence saying why.";

/// A model that answers a judge's prompt.
pub trait Model {
    /// The model's name, part of every cached sample's key.
    fn name(&self) -> String;
    /// The model's reply to one prompt, or why there is none.
    fn ask(&self, system: &str, user: &str) -> std::result::Result<String, String>;
}

/// The judges a plane's runs are put to, checked against the checks they calibrate by.
#[derive(Debug, Clone, Default)]
pub struct Judges(Vec<JudgeRule>);

impl Judges {
    /// Leaves out a judge left empty; refuses one with no name or rubric, a name
    /// a check or judge already uses, no samples, or an `against` that names no
    /// check, where with none configured the check is `outcome`.
    pub fn new(rules: &[JudgeRule], checks: &[CheckRule]) -> Result<Self> {
        let rules: Vec<JudgeRule> = rules.iter().filter(|r| !r.is_empty()).cloned().collect();
        let mut names: Vec<&str> = checks
            .iter()
            .filter(|c| !c.is_empty())
            .map(|c| c.name.as_str())
            .collect();
        if names.is_empty() {
            names.push(OUTCOME);
        }
        let mut seen: AHashSet<&str> = names.iter().copied().collect();
        for rule in &rules {
            let refuse = |what: &str| Error::Check {
                name: rule.name.clone(),
                what: what.to_string(),
            };
            if rule.name.is_empty() {
                return Err(refuse("a judge needs a `name`"));
            }
            if !seen.insert(rule.name.as_str()) {
                return Err(refuse("the name is used by a check or an earlier judge"));
            }
            if rule.rubric.trim().is_empty() {
                return Err(refuse("a judge needs a `rubric`"));
            }
            if rule.samples == 0 {
                return Err(refuse("`samples` must be at least 1"));
            }
            if let Some(against) = &rule.against
                && !names.contains(&against.as_str())
            {
                return Err(refuse(&format!("`against` names no check `{against}`")));
            }
        }
        Ok(Self(rules))
    }

    /// Whether no judge is configured.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The judges, in the order configured.
    pub fn rules(&self) -> &[JudgeRule] {
        &self.0
    }
}

/// How far one judge can be trusted, from the runs both it and its check judged.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Calibration {
    /// What it is calibrated against: a check's name, or `all checks`.
    pub against: String,
    /// Runs with both a verdict and the check's.
    pub runs: usize,
    /// Of those, runs where the two agreed.
    pub agreed: usize,
    /// Cohen's kappa; absent when either side never varies.
    pub kappa: Option<f64>,
    /// Of the runs asked more than once, the share whose samples disagreed.
    pub flip_rate: Option<f64>,
    /// Whether `compare` may use the verdicts.
    pub calibrated: bool,
}

impl Calibration {
    /// One line for a person.
    pub fn render(&self) -> String {
        let kappa = self.kappa.map_or_else(
            || "κ n/a".to_string(),
            |k| format!("κ {:.2}", if k.abs() < 0.005 { 0.0 } else { k }),
        );
        let flips = self
            .flip_rate
            .map(|f| format!(", {:.0}% of repeated asks flipped", f * 100.0))
            .unwrap_or_default();
        format!(
            "{} against {}: agreed on {}/{} runs, {kappa}{flips}",
            if self.calibrated {
                "calibrated"
            } else {
                "uncalibrated"
            },
            self.against,
            self.agreed,
            self.runs
        )
    }
}

/// What one judge found across the plane.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// The judge's name.
    pub name: String,
    /// Runs with a verdict.
    pub judged: usize,
    /// Of those, runs that passed.
    pub passed: usize,
    /// Runs whose samples split evenly, so have no verdict.
    pub split: usize,
    /// How far it can be trusted.
    pub calibration: Calibration,
}

/// Distinct reasons a sample was not cached, at most, in a report.
const UNREAD_SHOWN: usize = 5;

/// What judging a plane's runs did, or would do.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Judged {
    /// Whether the model was asked and the verdicts written.
    pub mode: Mode,
    /// Live runs in the plane.
    pub runs: usize,
    /// Replayed runs left unjudged.
    pub replays: usize,
    /// Samples still to ask for (preview), or asked for and not answered (apply).
    pub wanted: usize,
    /// Samples the model was asked for.
    pub asked: usize,
    /// Replies that said neither PASS nor FAIL, or failed; not cached.
    pub unread: Vec<String>,
    /// One report per judge.
    pub reports: Vec<Report>,
    /// Judges whose verdicts the plane holds and the config no longer names;
    /// apply removes their verdicts, so `compare` stops testing them.
    pub retired: Vec<String>,
}

impl Judged {
    /// A report for a person.
    pub fn render(&self, plane: &RunsPlane) -> String {
        let mut out = format!("{} run(s) in `{}`\n", self.runs, plane.as_str());
        if self.replays > 0 {
            out.push_str(&format!(
                "  {} replayed run(s) left out: served recorded answers, so not samples of the model\n",
                self.replays
            ));
        }
        if self.reports.is_empty() {
            out.push_str(
                "no judges: no run is put to a model, and its outcome is left to people\n",
            );
        }
        if !self.retired.is_empty() {
            let names = self.retired.join(", ");
            out.push_str(&match self.mode {
                Mode::Preview => format!(
                    "dry run: the verdicts of {names}, no longer configured, would be retired; pass --apply to retire them\n"
                ),
                Mode::Apply => format!("retired the verdicts of {names}, no longer configured\n"),
            });
        }
        for r in &self.reports {
            out.push_str(&format!(
                "  {}: {}/{} passed{}\n    {}\n",
                r.name,
                r.passed,
                r.judged,
                if r.split > 0 {
                    format!(", {} split evenly", r.split)
                } else {
                    String::new()
                },
                r.calibration.render()
            ));
        }
        match self.mode {
            Mode::Preview if self.wanted > 0 => out.push_str(&format!(
                "dry run: {} model call(s) needed; pass --apply to make them\n",
                self.wanted
            )),
            Mode::Apply if !self.reports.is_empty() => {
                out.push_str(&format!(
                    "{} model call(s) made, {} not cached\n",
                    self.asked,
                    self.unread.len()
                ));
                let mut reasons: Vec<(&str, usize)> = Vec::new();
                for why in &self.unread {
                    match reasons.iter_mut().find(|(r, _)| *r == why.as_str()) {
                        Some((_, n)) => *n += 1,
                        None => reasons.push((why, 1)),
                    }
                }
                for (why, n) in reasons.iter().take(UNREAD_SHOWN) {
                    let times = if *n > 1 {
                        format!(" (×{n})")
                    } else {
                        String::new()
                    };
                    out.push_str(&format!("  not cached{times}: {why}\n"));
                }
                if reasons.len() > UNREAD_SHOWN {
                    out.push_str(&format!(
                        "  … {} more reason(s)\n",
                        reasons.len() - UNREAD_SHOWN
                    ));
                }
            }
            Mode::Preview | Mode::Apply => {}
        }
        out
    }
}

/// One run, read once for every judge.
struct Run {
    id: NodeId,
    last: NodeId,
    task: String,
    transcript: Transcript,
    checks: BTreeMap<String, bool>,
}

/// Puts every run in `plane` to every judge. In preview nothing is asked and
/// the cached samples are tallied; on apply each judge's `model` is asked for
/// the samples still missing, and verdicts and calibration are written, which
/// retires the verdicts of a judge the config no longer names.
pub fn judge(
    db: &Database,
    plane: &RunsPlane,
    judges: &Judges,
    models: &AHashMap<String, Box<dyn Model>>,
    mode: Mode,
) -> Result<Judged> {
    let handle = plane.open(db)?;
    let (runs, replays) = read_runs(&handle)?;
    let mut judged = Judged {
        mode,
        runs: runs.len(),
        replays,
        retired: calibrations(&handle)?
            .into_keys()
            .filter(|name| !judges.rules().iter().any(|r| &r.name == name))
            .collect(),
        ..Judged::default()
    };
    let mut run_verdicts: AHashMap<NodeId, BTreeMap<String, bool>> = AHashMap::new();
    let mut node_samples: AHashMap<NodeId, Value> = AHashMap::new();
    let mut calibrations = serde_json::Map::new();
    for rule in judges.rules() {
        let model = models.get(&rule.name);
        let key = cache_key(rule, model.map(|m| m.name()));
        let mut pairs = Vec::new();
        let mut flips = (0, 0);
        let mut report = Report {
            name: rule.name.clone(),
            ..Report::default()
        };
        for run in &runs {
            let samples = node_samples
                .entry(run.last)
                .or_insert_with(|| cached(&handle, run.last));
            let mut have = sample_list(samples, &rule.name, key.as_deref());
            let missing = (rule.samples as usize).saturating_sub(have.len());
            if missing > 0 {
                match (mode, model, &key) {
                    (Mode::Apply, Some(model), Some(key)) => {
                        let (system, user) = prompt(rule, run);
                        for _ in 0..missing {
                            judged.asked += 1;
                            match model.ask(&system, &user).map(|r| read(&r)) {
                                Ok(Some(pass)) => have.push(pass),
                                Ok(None) => judged.unread.push(format!(
                                    "{}: a reply that is neither PASS nor FAIL",
                                    rule.name
                                )),
                                Err(why) => judged.unread.push(format!("{}: {why}", rule.name)),
                            }
                        }
                        store(samples, &rule.name, key, &have);
                    }
                    _ => judged.wanted += missing,
                }
            }
            let used = &have[..have.len().min(rule.samples as usize)];
            if used.len() > 1 {
                flips.1 += 1;
                flips.0 += usize::from(used.iter().any(|p| *p != used[0]));
            }
            let Some(pass) = majority(used) else {
                report.split += usize::from(!used.is_empty());
                continue;
            };
            report.judged += 1;
            report.passed += usize::from(pass);
            run_verdicts
                .entry(run.id)
                .or_default()
                .insert(rule.name.clone(), pass);
            if let Some(truth) = against(rule, &run.checks) {
                pairs.push((pass, truth));
            }
        }
        report.calibration = calibrate(rule, &pairs, flips);
        calibrations.insert(
            rule.name.clone(),
            serde_json::to_value(&report.calibration).unwrap_or_default(),
        );
        judged.reports.push(report);
    }
    if mode == Mode::Apply && !(judges.is_empty() && judged.retired.is_empty()) {
        write(&handle, &runs, &run_verdicts, &node_samples, calibrations)?;
    }
    Ok(judged)
}

/// Every live run of every task, with what judging needs of it, and how many
/// replayed runs were left out.
fn read_runs(handle: &PlaneHandle<'_>) -> Result<(Vec<Run>, usize)> {
    let mut paths = Paths::new(handle);
    let (mut runs, mut replays) = (Vec::new(), 0);
    for task in handle.query().scan_label("Task").nodes()? {
        for path in paths.of_task(task.id)? {
            let Some(node) = handle.node_by_key(&path.run)? else {
                continue;
            };
            if crate::path::replayed(handle, &node, &path)? {
                replays += 1;
                continue;
            }
            if path.nodes.len() < 3 {
                continue;
            }
            runs.push(Run {
                id: node.id,
                last: *path.nodes.last().unwrap_or(&task.id),
                task: text(&task, "text"),
                transcript: Transcript::of(handle, &path)?,
                checks: serde_json::from_str(&text(&node, CHECKS)).unwrap_or_default(),
            });
        }
    }
    Ok((runs, replays))
}

/// The key a judge's samples are cached under: its model and the prompt's hash.
fn cache_key(rule: &JudgeRule, model: Option<String>) -> Option<String> {
    let model = model?;
    let mut hash = Sha256::new();
    for part in [PROMPT_VERSION, SYSTEM, &rule.rubric] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    let hex: String = hash.finalize()[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(format!("{model}#{hex}"))
}

/// The prompt a run is judged with: the fixed instructions, then the run and the rubric.
fn prompt(rule: &JudgeRule, run: &Run) -> (String, String) {
    let mut grounds = Vec::new();
    let mut room = GROUNDS_CHARS;
    for g in run.transcript.grounds.iter().rev() {
        let g = clip(g, GROUND_CHARS.min(room));
        if g.is_empty() {
            break;
        }
        room -= g.chars().count();
        grounds.push(g);
    }
    grounds.reverse();
    let user = format!(
        "Task:\n{}\n\nWhat the agent was given, oldest first:\n---\n{}\n---\n\nThe agent's final answer:\n{}\n\nRubric:\n{}\n",
        run.task,
        grounds.join("\n---\n"),
        run.transcript.answer,
        rule.rubric
    );
    (SYSTEM.to_string(), user)
}

/// At most `max` characters of `s`, marked where cut.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let kept: String = s.chars().take(max.saturating_sub(1)).collect();
    if kept.is_empty() { kept } else { kept + "…" }
}

/// A reply's verdict: PASS or FAIL at the start of its first non-empty line.
fn read(reply: &str) -> Option<bool> {
    let first = reply
        .lines()
        .map(|l| l.trim().trim_start_matches(['*', '#', '`', ' ']))
        .find(|l| !l.is_empty())?
        .to_ascii_uppercase();
    if first.starts_with("PASS") {
        Some(true)
    } else if first.starts_with("FAIL") {
        Some(false)
    } else {
        None
    }
}

/// The verdict most samples gave; none for no samples or an even split.
fn majority(samples: &[bool]) -> Option<bool> {
    let pass = samples.iter().filter(|p| **p).count();
    let fail = samples.len() - pass;
    (pass != fail).then_some(pass > fail)
}

/// The check's verdict a judge is calibrated against, if the run has it.
fn against(rule: &JudgeRule, checks: &BTreeMap<String, bool>) -> Option<bool> {
    match &rule.against {
        Some(name) => checks.get(name).copied(),
        None if checks.is_empty() => None,
        None => Some(checks.values().all(|p| *p)),
    }
}

/// Agreement, kappa and flip rate over `(verdict, check)` pairs.
fn calibrate(rule: &JudgeRule, pairs: &[(bool, bool)], flips: (usize, usize)) -> Calibration {
    let runs = pairs.len();
    let agreed = pairs.iter().filter(|(j, c)| j == c).count();
    let kappa = kappa(pairs);
    Calibration {
        against: rule
            .against
            .clone()
            .unwrap_or_else(|| "all checks".to_string()),
        runs,
        agreed,
        kappa,
        flip_rate: (flips.1 > 0).then_some(flips.0 as f64 / flips.1 as f64),
        calibrated: runs >= rule.min_runs && kappa.is_some_and(|k| k >= rule.min_kappa.0),
    }
}

/// Cohen's kappa of two binary raters; none when chance agreement is certain.
fn kappa(pairs: &[(bool, bool)]) -> Option<f64> {
    if pairs.is_empty() {
        return None;
    }
    let n = pairs.len() as f64;
    let observed = pairs.iter().filter(|(a, b)| a == b).count() as f64 / n;
    let a = pairs.iter().filter(|(a, _)| *a).count() as f64 / n;
    let b = pairs.iter().filter(|(_, b)| *b).count() as f64 / n;
    let chance = a * b + (1.0 - a) * (1.0 - b);
    (chance < 1.0).then_some((observed - chance) / (1.0 - chance))
}

/// The samples cached on a node, as `{judge: {key: [pass, …]}}`.
fn cached(handle: &PlaneHandle<'_>, node: NodeId) -> Value {
    handle
        .node(node)
        .ok()
        .flatten()
        .and_then(|n| serde_json::from_str(&text(&n, SAMPLES)).ok())
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
}

fn sample_list(samples: &Value, judge: &str, key: Option<&str>) -> Vec<bool> {
    key.and_then(|k| samples.get(judge)?.get(k)?.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_bool)
        .collect()
}

fn store(samples: &mut Value, judge: &str, key: &str, have: &[bool]) {
    if let Some(all) = samples.as_object_mut() {
        let entry = all
            .entry(judge.to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(by_key) = entry.as_object_mut() {
            by_key.insert(key.to_string(), Value::from(have.to_vec()));
        }
    }
}

/// Writes the samples, each run's verdicts and the plane's calibration.
fn write(
    handle: &PlaneHandle<'_>,
    runs: &[Run],
    verdicts: &AHashMap<NodeId, BTreeMap<String, bool>>,
    samples: &AHashMap<NodeId, Value>,
    calibrations: serde_json::Map<String, Value>,
) -> Result<()> {
    let mut txn = handle.write()?;
    for (node, value) in samples {
        if value.as_object().is_some_and(|o| !o.is_empty()) {
            txn.set_prop(
                *node,
                SAMPLES,
                PropDesc::new(PropValue::Str(value.to_string())),
            )?;
        }
    }
    for run in runs {
        let json = serde_json::to_string(&verdicts.get(&run.id).cloned().unwrap_or_default())
            .unwrap_or_default();
        txn.set_prop(run.id, JUDGED, PropDesc::new(PropValue::Str(json)))?;
    }
    txn.commit()?;
    let json = Value::Object(calibrations).to_string();
    handle.update_properties(|props| {
        props.insert(CALIBRATION.to_string(), PropDesc::new(PropValue::Str(json)));
    })?;
    Ok(())
}

/// Each judge's calibration as stored on the plane, by name.
pub fn calibrations(handle: &PlaneHandle<'_>) -> Result<BTreeMap<String, Calibration>> {
    let props = handle.properties()?;
    Ok(match props.get(CALIBRATION).map(|p| &p.value) {
        Some(PropValue::Str(s)) => serde_json::from_str(s).unwrap_or_default(),
        _ => BTreeMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::checks::{Checks, check};
    use crate::claude_code;
    use crate::fold::{Import, Source, fold};

    /// Replies in turn, counting the prompts it was asked.
    struct Scripted {
        replies: Vec<&'static str>,
        asked: RefCell<Vec<String>>,
    }

    impl Model for Scripted {
        fn name(&self) -> String {
            "scripted".into()
        }

        fn ask(&self, _system: &str, user: &str) -> std::result::Result<String, String> {
            let mut asked = self.asked.borrow_mut();
            asked.push(user.to_string());
            match self.replies[(asked.len() - 1) % self.replies.len()] {
                "ERR" => Err("the provider is down".into()),
                r => Ok(r.to_string()),
            }
        }
    }

    fn scripted(replies: &[&'static str]) -> Box<dyn Model> {
        Box::new(Scripted {
            replies: replies.to_vec(),
            asked: RefCell::new(Vec::new()),
        })
    }

    fn rule(name: &str) -> JudgeRule {
        JudgeRule {
            name: name.into(),
            rubric: "The answer is right.".into(),
            ..JudgeRule::default()
        }
    }

    fn check_rule(name: &str) -> CheckRule {
        CheckRule {
            name: name.into(),
            final_matches: Some(".".into()),
            grounded_numbers: false,
        }
    }

    /// The fixture's three runs, with every check run on them.
    fn db() -> (Database, RunsPlane) {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
        let export = claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap();
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("fixture");
        fold(
            &db,
            &plane,
            &Import::plain(Source::CLAUDE_CODE, &export),
            Mode::Apply,
        )
        .unwrap();
        let checks = Checks::new(&[check_rule("said")]).unwrap();
        check(&db, &plane, &checks, Mode::Apply).unwrap();
        (db, plane)
    }

    fn models(name: &str, model: Box<dyn Model>) -> AHashMap<String, Box<dyn Model>> {
        AHashMap::from_iter([(name.to_string(), model)])
    }

    #[test]
    fn a_judge_must_be_named_once_have_a_rubric_and_calibrate_against_a_check() {
        let checks = [check_rule("said")];
        let refused = |r: JudgeRule| Judges::new(&[r], &checks).unwrap_err().to_string();
        assert!(refused(rule("")).contains("needs a `name`"));
        assert!(refused(rule("said")).contains("used by a check"));
        assert!(
            refused(JudgeRule {
                rubric: " ".into(),
                ..rule("j")
            })
            .contains("`rubric`")
        );
        assert!(
            refused(JudgeRule {
                samples: 0,
                ..rule("j")
            })
            .contains("at least 1")
        );
        assert!(
            refused(JudgeRule {
                against: Some("nope".into()),
                ..rule("j")
            })
            .contains("no check `nope`")
        );
        assert!(Judges::new(&[rule("j"), rule("j")], &checks).is_err());
        let ok = Judges::new(
            &[JudgeRule {
                against: Some("said".into()),
                ..rule("j")
            }],
            &checks,
        );
        assert_eq!(ok.unwrap().rules().len(), 1);
    }

    #[test]
    fn a_judge_left_empty_is_no_judge_and_one_half_written_is_refused() {
        let checks = [check_rule("said")];
        let empty = Judges::new(&[JudgeRule::default()], &checks).unwrap();
        assert!(empty.is_empty());
        let both = Judges::new(&[JudgeRule::default(), rule("j")], &checks).unwrap();
        assert_eq!(both.rules().len(), 1);
        let half = JudgeRule {
            samples: 3,
            ..JudgeRule::default()
        };
        assert!(Judges::new(&[half], &checks).is_err());
    }

    #[test]
    fn a_reply_is_read_from_its_first_line() {
        assert_eq!(read("PASS\nbecause"), Some(true));
        assert_eq!(read("\n  **fail** — wrong total"), Some(false));
        assert_eq!(read("Passing grade"), Some(true));
        assert_eq!(read("I think it passes"), None);
        assert_eq!(read(""), None);
    }

    #[test]
    fn the_majority_decides_and_an_even_split_decides_nothing() {
        assert_eq!(majority(&[true, false, true]), Some(true));
        assert_eq!(majority(&[false]), Some(false));
        assert_eq!(majority(&[true, false]), None);
        assert_eq!(majority(&[]), None);
    }

    #[test]
    fn kappa_is_one_for_agreement_zero_for_chance_and_absent_without_variety() {
        let same = [(true, true), (false, false), (true, true), (false, false)];
        assert_eq!(kappa(&same), Some(1.0));
        let chance = [(true, true), (true, false), (false, true), (false, false)];
        assert_eq!(kappa(&chance), Some(0.0));
        assert_eq!(kappa(&[(true, true), (true, true)]), None);
        assert_eq!(kappa(&[]), None);
    }

    #[test]
    fn calibration_needs_both_enough_runs_and_enough_kappa() {
        let agree: Vec<_> = (0..20).map(|i| (i % 2 == 0, i % 2 == 0)).collect();
        let c = calibrate(&rule("j"), &agree, (0, 0));
        assert!(c.calibrated, "{c:?}");
        assert_eq!(
            (c.runs, c.agreed, c.against.as_str()),
            (20, 20, "all checks")
        );
        assert!(
            !calibrate(&rule("j"), &agree[..19], (0, 0)).calibrated,
            "too few runs"
        );
        let mut noisy = agree.clone();
        for p in noisy.iter_mut().take(6) {
            p.0 = !p.0;
        }
        let c = calibrate(&rule("j"), &noisy, (1, 4));
        assert!(!c.calibrated, "κ {:?}", c.kappa);
        assert_eq!(c.flip_rate, Some(0.25));
        assert!(
            c.render()
                .starts_with("uncalibrated against all checks: agreed on 14/20")
        );
    }

    #[test]
    fn a_preview_asks_nothing_and_says_what_applying_would_cost() {
        let (db, plane) = db();
        let judges = Judges::new(&[rule("right")], &[check_rule("said")]).unwrap();
        let judged = judge(&db, &plane, &judges, &AHashMap::new(), Mode::Preview).unwrap();
        assert_eq!((judged.runs, judged.wanted, judged.asked), (3, 3, 0));
        assert!(judged.render(&plane).contains("3 model call(s) needed"));
        let run = plane.open(&db).unwrap();
        assert!(calibrations(&run).unwrap().is_empty(), "nothing written");

        let passes = || models("right", scripted(&["PASS", "PASS", "PASS"]));
        judge(&db, &plane, &judges, &passes(), Mode::Apply).unwrap();
        let after = judge(&db, &plane, &judges, &passes(), Mode::Preview).unwrap();
        assert_eq!((after.wanted, after.asked), (0, 0), "the cache is read");
        assert_eq!(after.reports[0].judged, 3);
    }

    #[test]
    fn a_replayed_run_is_left_unjudged_and_counted() {
        let (db, plane) = db();
        let handle = plane.open(&db).unwrap();
        let first = handle.query().scan_label("Run").nodes().unwrap()[0].id;
        let mut txn = handle.write().unwrap();
        let replay = dr_strange_core::PropDesc::new(PropValue::Str("replay".into()));
        txn.set_prop(first, "served", replay).unwrap();
        txn.commit().unwrap();

        let judges = Judges::new(&[rule("right")], &[check_rule("said")]).unwrap();
        let judged = judge(&db, &plane, &judges, &AHashMap::new(), Mode::Preview).unwrap();
        assert_eq!((judged.runs, judged.replays, judged.wanted), (2, 1, 2));
        let said = judged.render(&plane);
        assert!(said.contains("1 replayed run(s) left out"), "{said}");
    }

    #[test]
    fn with_no_judge_nothing_is_asked_and_apply_retires_the_stored_verdicts() {
        let (db, plane) = db();
        let checks = [check_rule("said")];
        let judges = Judges::new(&[rule("right")], &checks).unwrap();
        let passes = models("right", scripted(&["PASS"]));
        judge(&db, &plane, &judges, &passes, Mode::Apply).unwrap();
        let none = Judges::new(&[JudgeRule::default()], &checks).unwrap();

        let preview = judge(&db, &plane, &none, &passes, Mode::Preview).unwrap();
        assert_eq!(
            (preview.asked, preview.retired.as_slice()),
            (0, ["right".to_string()].as_slice())
        );
        let said = preview.render(&plane);
        assert!(said.contains("left to people"), "{said}");
        assert!(said.contains("would be retired"), "{said}");
        let handle = plane.open(&db).unwrap();
        assert!(
            calibrations(&handle).unwrap().contains_key("right"),
            "a preview writes nothing"
        );

        let applied = judge(&db, &plane, &none, &passes, Mode::Apply).unwrap();
        assert_eq!(applied.asked, 0);
        assert!(
            applied
                .render(&plane)
                .contains("retired the verdicts of right")
        );
        assert!(calibrations(&handle).unwrap().is_empty());
        for run in read_runs(&handle).unwrap().0 {
            let node = handle.node(run.id).unwrap().unwrap();
            assert_eq!(text(&node, JUDGED), "{}");
        }
        let again = judge(&db, &plane, &none, &passes, Mode::Apply).unwrap();
        assert!(again.retired.is_empty(), "nothing is left to retire");
        assert!(!again.render(&plane).contains("model call"));
    }

    #[test]
    fn verdicts_are_cached_per_model_and_prompt_and_stored_on_each_run() {
        let (db, plane) = db();
        let judges = Judges::new(&[rule("right")], &[check_rule("said")]).unwrap();
        let first = judge(
            &db,
            &plane,
            &judges,
            &models("right", scripted(&["PASS", "FAIL"])),
            Mode::Apply,
        )
        .unwrap();
        assert_eq!(first.asked, 3);
        let r = &first.reports[0];
        assert_eq!((r.judged, r.passed), (3, 2));
        assert_eq!(r.calibration.runs, 3, "every run carries the check");
        assert!(!r.calibration.calibrated, "three runs are too few");

        let again = judge(
            &db,
            &plane,
            &judges,
            &models("right", scripted(&["FAIL"])),
            Mode::Apply,
        )
        .unwrap();
        assert_eq!(again.asked, 0, "every sample came from the cache");
        assert_eq!(again.reports[0].passed, 2);

        let reworded = Judges::new(
            &[JudgeRule {
                rubric: "The total is right.".into(),
                ..rule("right")
            }],
            &[check_rule("said")],
        )
        .unwrap();
        let fresh = judge(
            &db,
            &plane,
            &reworded,
            &models("right", scripted(&["FAIL"])),
            Mode::Apply,
        )
        .unwrap();
        assert_eq!(
            (fresh.asked, fresh.reports[0].passed),
            (3, 0),
            "a new rubric is a new prompt"
        );

        let handle = plane.open(&db).unwrap();
        let stored = calibrations(&handle).unwrap();
        assert_eq!(stored["right"].runs, 3);
        let runs = handle.query().scan_label("Run").nodes().unwrap();
        assert!(runs.iter().all(|r| text(r, JUDGED) == r#"{"right":false}"#));
    }

    #[test]
    fn repeated_asks_take_the_majority_and_report_the_flips() {
        let (db, plane) = db();
        let judges = Judges::new(
            &[JudgeRule {
                samples: 3,
                ..rule("right")
            }],
            &[check_rule("said")],
        )
        .unwrap();
        let judged = judge(
            &db,
            &plane,
            &judges,
            &models("right", scripted(&["PASS", "PASS", "FAIL"])),
            Mode::Apply,
        )
        .unwrap();
        assert_eq!(judged.asked, 9);
        assert_eq!(judged.reports[0].passed, 3);
        assert_eq!(judged.reports[0].calibration.flip_rate, Some(1.0));

        let more = Judges::new(
            &[JudgeRule {
                samples: 4,
                ..rule("right")
            }],
            &[check_rule("said")],
        )
        .unwrap();
        let tied = judge(
            &db,
            &plane,
            &more,
            &models("right", scripted(&["FAIL"])),
            Mode::Apply,
        )
        .unwrap();
        assert_eq!(tied.asked, 3, "only the missing sample is asked for");
        assert_eq!(tied.reports[0].split, 3, "two each way is no verdict");
    }

    #[test]
    fn a_kappa_that_rounds_to_zero_is_shown_without_a_sign() {
        let c = Calibration {
            against: "said".into(),
            runs: 3,
            agreed: 1,
            kappa: Some(-1e-17),
            ..Calibration::default()
        };
        assert!(c.render().contains("κ 0.00"), "{}", c.render());
    }

    #[test]
    fn a_failed_or_unreadable_reply_is_reported_and_not_cached() {
        let (db, plane) = db();
        let judges = Judges::new(&[rule("right")], &[check_rule("said")]).unwrap();
        let judged = judge(
            &db,
            &plane,
            &judges,
            &models("right", scripted(&["ERR", "maybe", "PASS"])),
            Mode::Apply,
        )
        .unwrap();
        assert_eq!(judged.unread.len(), 2);
        assert_eq!(judged.reports[0].judged, 1);
        let shown = judged.render(&plane);
        assert!(
            shown.contains("3 model call(s) made, 2 not cached"),
            "{shown}"
        );
        assert!(
            shown.contains("not cached: right: the provider is down"),
            "{shown}"
        );
        let down = judge(
            &db,
            &plane,
            &judges,
            &models("right", scripted(&["ERR", "ERR"])),
            Mode::Apply,
        )
        .unwrap();
        assert!(
            down.render(&plane)
                .contains("not cached (×2): right: the provider is down"),
            "{}",
            down.render(&plane)
        );
        let retry = judge(
            &db,
            &plane,
            &judges,
            &models("right", scripted(&["PASS", "PASS"])),
            Mode::Apply,
        )
        .unwrap();
        assert_eq!(retry.asked, 2, "only what was not cached");
    }

    #[test]
    fn the_prompt_keeps_the_latest_grounds_within_its_limit() {
        let run = Run {
            id: NodeId(1),
            last: NodeId(2),
            task: "sum it".into(),
            transcript: Transcript {
                answer: "42".into(),
                grounds: (0..30)
                    .map(|i| format!("{i}:{}", "x".repeat(1_500)))
                    .collect(),
            },
            checks: BTreeMap::new(),
        };
        let (system, user) = prompt(&rule("j"), &run);
        assert!(system.contains("PASS or FAIL"));
        assert!(
            user.contains("29:") && !user.contains("\n0:"),
            "the oldest is dropped first"
        );
        assert!(user.contains("Rubric:\nThe answer is right."));
        assert!(user.chars().count() < GROUNDS_CHARS + 500);
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
    }
}
