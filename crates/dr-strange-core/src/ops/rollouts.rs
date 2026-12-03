//! The rollouts of a workload, and the commits each one shipped
//! (`arch/10-ops.md` §6).
//!
//! A rollout's `revision` is resolved when it is read, as an image's is, and
//! what it shipped is the range between its commit and the one of the rollout
//! it superseded — `B ^A` over the history plane, never a guess from time.

use super::{DEPLOY_EVENT, Provenance, commit_line, key_of, resolved, step};
use std::collections::BTreeMap;

use crate::api::PlaneHandle;
use crate::compact::prop_str;
use crate::error::Result;
use crate::rev::{Between, BetweenAnswer, CommitRef, Direction, between, descendants};
use crate::types::{Dir, NodeRecord, PropValue};

/// Rollouts listed per chain before the answer says how many it left out.
const ROLLOUTS_SHOWN: usize = 10;
/// Commits listed under one rollout before the same.
const COMMITS_SHOWN: usize = 5;
/// The edge from a rollout to the workload it rolled out.
const DEPLOYED: &str = "DEPLOYED";
/// The edge from a rollout to the one it replaced.
const SUPERSEDES: &str = "SUPERSEDES";

/// One rollout of a workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rollout {
    /// The `DeployEvent` key.
    pub key: String,
    /// The `SUPERSEDES` chain it is in: its source, environment and workload.
    pub chain: String,
    /// Its place in that chain, when the source numbers its rollouts.
    pub sequence: Option<i64>,
    /// When it happened, as recorded.
    pub at: Option<String>,
    /// How it ended.
    pub status: String,
    /// What its revision turned out to name; `None` when it recorded none.
    pub revision: Option<Provenance>,
    /// What it shipped, measured against the rollout it superseded.
    pub shipped: Shipped,
}

impl Rollout {
    /// How a line names it.
    pub fn label(&self) -> String {
        label(self.sequence, &self.key)
    }
}

/// What a rollout shipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shipped {
    /// Both commits resolved: the range from the superseded rollout's commit to this one's.
    Range {
        /// The superseded rollout, as a line names it.
        previous: String,
        /// The commits between the two.
        between: Between,
    },
    /// It supersedes nothing this plane recorded.
    First,
    /// The range cannot be stated, and why.
    Unstated(String),
}

/// Every rollout of `workload`, grouped by chain and newest first within one.
pub fn rollouts(
    ops: &PlaneHandle<'_>,
    history: Option<&PlaneHandle<'_>>,
    workload: &NodeRecord,
) -> Result<Vec<Rollout>> {
    let mut out = Vec::new();
    for event in step(ops, workload, Dir::In, DEPLOYED)? {
        out.push(rollout(ops, history, &event)?);
    }
    out.sort_by(|a, b| {
        (&a.chain, std::cmp::Reverse(a.sequence), &a.key).cmp(&(
            &b.chain,
            std::cmp::Reverse(b.sequence),
            &b.key,
        ))
    });
    Ok(out)
}

/// One `DeployEvent`, its revision resolved and its range measured.
pub fn rollout(
    ops: &PlaneHandle<'_>,
    history: Option<&PlaneHandle<'_>>,
    event: &NodeRecord,
) -> Result<Rollout> {
    let revision = revision_of(event, history)?;
    let shipped = match step(ops, event, Dir::Out, SUPERSEDES)?.first() {
        None => Shipped::First,
        Some(previous) => {
            let before = revision_of(previous, history)?;
            range(history, previous, before.as_ref(), revision.as_ref())?
        }
    };
    let props = &event.properties;
    Ok(Rollout {
        key: key_of(event),
        chain: prop_str(props, "chain").unwrap_or_default().to_string(),
        sequence: sequence(event),
        at: prop_str(props, "at").map(str::to_string),
        status: prop_str(props, "status").unwrap_or("unknown").to_string(),
        revision,
        shipped,
    })
}

/// The answer for one rollout asked about by its key.
pub(super) fn render_one(
    ops: &PlaneHandle<'_>,
    history: Option<&PlaneHandle<'_>>,
    event: &NodeRecord,
) -> Result<String> {
    let r = rollout(ops, history, event)?;
    let props = &event.properties;
    let mut out = format!("DeployEvent {}\n", r.key);
    let workload = match (
        step(ops, event, Dir::Out, DEPLOYED)?.first(),
        prop_str(props, "workload"),
    ) {
        (Some(w), _) => format!("rolled out {}", key_of(w)),
        (None, Some(named)) => format!("rolled out {named}, which this plane does not declare"),
        (None, None) => "names no workload".to_string(),
    };
    out.push_str(&format!("  {workload}, in the chain {}\n", r.chain));
    for line in rollout_lines(&r).lines() {
        out.push_str(line.strip_prefix("    ").unwrap_or(line));
        out.push('\n');
    }
    let images: Vec<String> = step(ops, event, Dir::Out, super::USES_IMAGE)?
        .iter()
        .map(key_of)
        .collect();
    if !images.is_empty() {
        out.push_str(&format!("  images: {}\n", images.join(", ")));
    }
    if let Some(config) = prop_str(props, "config_revision") {
        out.push_str(&format!(
            "  configuration at {config}, which is not the code's revision\n"
        ));
    }
    if let Some(cause) = prop_str(props, "change_cause") {
        out.push_str(&format!("  cause: {cause}\n"));
    }
    out.push_str(&match step(ops, event, Dir::In, SUPERSEDES)?.first() {
        Some(next) => format!("  superseded by {}\n", label(sequence(next), &key_of(next))),
        None => {
            "  superseded by nothing this plane recorded — the newest in its chain\n".to_string()
        }
    });
    Ok(out)
}

/// One rollout, as a line that names where a commit went names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// How a line names it.
    pub label: String,
    /// When it happened, as recorded.
    pub at: Option<String>,
    /// How it ended.
    pub status: String,
    /// The commit it ran, when its revision named exactly one.
    pub commit: Option<CommitRef>,
}

/// Where one chain first carried a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    /// The chain.
    pub chain: String,
    /// The first rollout whose commit is the asked one or descends from it.
    pub first: Stop,
    /// The chain's newest rollout.
    pub newest: Stop,
    /// Whether the newest still carries it; `None` when its commit is unknown.
    pub still: Option<bool>,
}

/// Every chain that carried a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarriedBy {
    /// One per chain that carried it, in chain order.
    pub chains: Vec<Carried>,
    /// Rollouts the plane holds, carrying it or not.
    pub rollouts: usize,
    /// The descendant walk stopped at its cap, so a rollout may carry it unseen.
    pub capped: bool,
}

/// Which rollouts carried `commit`: per chain the first, and whether the newest still does.
///
/// A failed or canceled rollout shipped nothing, so it is neither the first nor the newest.
pub fn carried(
    ops: &PlaneHandle<'_>,
    history: &PlaneHandle<'_>,
    commit: &CommitRef,
) -> Result<CarriedBy> {
    let events = ops.query().scan_label(DEPLOY_EVENT).nodes()?;
    let mut out = CarriedBy {
        chains: Vec::new(),
        rollouts: events.len(),
        capped: false,
    };
    let Some(reach) = descendants(history, &commit.sha)? else {
        return Ok(out);
    };
    out.capped = reach.capped;
    let mut chains: BTreeMap<String, Vec<(Option<i64>, String, Stop)>> = BTreeMap::new();
    for event in &events {
        let props = &event.properties;
        let status = prop_str(props, "status").unwrap_or("unknown").to_string();
        if matches!(status.as_str(), "failed" | "canceled") {
            continue;
        }
        let commit = match revision_of(event, Some(history))? {
            Some(Provenance::Commit(c)) => Some(c),
            _ => None,
        };
        let key = key_of(event);
        let stop = Stop {
            label: label(sequence(event), &key),
            at: prop_str(props, "at").map(str::to_string),
            status,
            commit,
        };
        let chain = prop_str(props, "chain").unwrap_or_default().to_string();
        chains
            .entry(chain)
            .or_default()
            .push((sequence(event), key, stop));
    }
    for (chain, mut stops) in chains {
        stops.sort_by(|a, b| (a.0.is_none(), a.0, &a.1).cmp(&(b.0.is_none(), b.0, &b.1)));
        let carries = |s: &Stop| s.commit.as_ref().is_some_and(|c| reach.contains(&c.sha));
        let Some((_, _, first)) = stops.iter().find(|(_, _, s)| carries(s)) else {
            continue;
        };
        let Some((_, _, newest)) = stops.last() else {
            continue;
        };
        out.chains.push(Carried {
            still: newest.commit.as_ref().map(|_| carries(newest)),
            chain,
            first: first.clone(),
            newest: newest.clone(),
        });
    }
    Ok(out)
}

/// The rolled-out section of a commit's answer; empty when the plane holds no rollouts.
pub(super) fn render_carried(by: &CarriedBy) -> String {
    if by.rollouts == 0 {
        return String::new();
    }
    let mut out = if by.chains.is_empty() {
        "  rolled out by no rollout this plane recorded\n".to_string()
    } else {
        "  rolled out, first in each chain:\n".to_string()
    };
    for c in &by.chains {
        let at = c
            .first
            .at
            .as_deref()
            .map(|a| format!("  {a}"))
            .unwrap_or_default();
        let commit = c
            .first
            .commit
            .as_ref()
            .map(|x| format!(", running {}", x.sha.short()))
            .unwrap_or_default();
        out.push_str(&format!(
            "    {}  {}{at}  {}{commit}\n",
            c.chain, c.first.label, c.first.status
        ));
        let newest = &c.newest.label;
        out.push_str(&match c.still {
            _ if c.first.label == c.newest.label => "      and it is the newest\n".to_string(),
            Some(true) => format!("      still carried by the newest, {newest}\n"),
            Some(false) => {
                format!(
                    "      not carried by the newest, {newest}: rolled back or diverged since\n"
                )
            }
            None => format!(
                "      the newest, {newest}, names no single commit, so whether it still runs is \
                 unstated\n"
            ),
        });
    }
    if by.capped {
        out.push_str(
            "  note: the descendant walk stopped at its cap, so a later rollout may carry it \
             unseen\n",
        );
    }
    out
}

/// A rollout's revision, resolved; `None` when it recorded none.
fn revision_of(
    event: &NodeRecord,
    history: Option<&PlaneHandle<'_>>,
) -> Result<Option<Provenance>> {
    match prop_str(&event.properties, "revision") {
        Some(revision) => resolved(revision, history).map(Some),
        None => Ok(None),
    }
}

/// What a rollout shipped since `previous`, or why that cannot be said.
fn range(
    history: Option<&PlaneHandle<'_>>,
    previous: &NodeRecord,
    before: Option<&Provenance>,
    after: Option<&Provenance>,
) -> Result<Shipped> {
    let named = label(sequence(previous), &key_of(previous));
    let (Some(history), Some(old), Some(new)) = (
        history,
        before.and_then(Provenance::commit),
        after.and_then(Provenance::commit),
    ) else {
        let side = if after.and_then(Provenance::commit).is_none() {
            "this rollout".to_string()
        } else {
            named
        };
        return Ok(Shipped::Unstated(format!(
            "what it shipped is unstated: {side} names no single commit"
        )));
    };
    Ok(match between(history, &old.sha, &new.sha)? {
        BetweenAnswer::Found(between) => Shipped::Range {
            previous: named,
            between,
        },
        BetweenAnswer::None(why) => {
            Shipped::Unstated(format!("what it shipped is unstated: {why}"))
        }
    })
}

/// Its place in its chain, when recorded.
fn sequence(event: &NodeRecord) -> Option<i64> {
    match event.properties.get("sequence").map(|d| &d.value) {
        Some(PropValue::Int(n)) => Some(*n),
        _ => None,
    }
}

/// How a line names a rollout: its sequence number, else its key.
fn label(sequence: Option<i64>, key: &str) -> String {
    match sequence {
        Some(n) => format!("#{n}"),
        None => key.to_string(),
    }
}

/// The rollouts section of a workload's answer; empty when it has none.
pub(super) fn render(rollouts: &[Rollout]) -> String {
    let mut out = String::new();
    if rollouts.is_empty() {
        return out;
    }
    out.push_str("  rollouts, newest first:\n");
    let mut chains: Vec<&str> = rollouts.iter().map(|r| r.chain.as_str()).collect();
    chains.dedup();
    for chain in chains {
        out.push_str(&format!("    {chain}\n"));
        let mine: Vec<&Rollout> = rollouts.iter().filter(|r| r.chain == chain).collect();
        for rollout in mine.iter().take(ROLLOUTS_SHOWN) {
            out.push_str(&rollout_lines(rollout));
        }
        if mine.len() > ROLLOUTS_SHOWN {
            out.push_str(&format!(
                "      … and {} more\n",
                mine.len() - ROLLOUTS_SHOWN
            ));
        }
        if mine.last().is_some_and(|r| r.shipped == Shipped::First) {
            out.push_str(
                "      note: the oldest rollout here is the oldest an import saw — the chain is a \
                 lower bound\n",
            );
        }
    }
    out
}

/// One rollout's line, and what it shipped beneath it.
fn rollout_lines(r: &Rollout) -> String {
    let at =
        r.at.as_deref()
            .map(|a| format!("  {a}"))
            .unwrap_or_default();
    let revision = match &r.revision {
        Some(p) if p.commit().is_some() => format!("→ {}", p.stated()),
        Some(p) => format!("— {}", p.stated()),
        None => "— no revision: neither the source nor a single image tag named one".to_string(),
    };
    let mut out = format!("      {}{at}  {}  {revision}\n", r.label(), r.status);
    match &r.shipped {
        Shipped::First => out.push_str(
            "        supersedes nothing this plane recorded, so what it shipped is unstated\n",
        ),
        Shipped::Unstated(why) => out.push_str(&format!("        {why}\n")),
        Shipped::Range { previous, between } => out.push_str(&shipped(previous, between)),
    }
    out
}

/// The range a rollout shipped, said in the direction it went.
fn shipped(previous: &str, b: &Between) -> String {
    let mut out = match b.direction() {
        Direction::Same => {
            format!("        the same commit as {previous}: a restart or a configuration change\n")
        }
        Direction::Forward => {
            let mut s = format!("        +{} commit(s) since {previous}\n", b.ahead.len());
            s.push_str(&listed(&b.ahead));
            s
        }
        Direction::Rollback => {
            let mut s = format!(
                "        rollback: {} commit(s) of {previous} undone\n",
                b.behind.len()
            );
            s.push_str(&listed(&b.behind));
            s
        }
        Direction::Diverged => {
            let mut s = format!(
                "        diverged from {previous}: +{} commit(s) it did not have, and {} of its own \
                 not carried\n",
                b.ahead.len(),
                b.behind.len()
            );
            s.push_str(&listed(&b.ahead));
            s.push_str("        not carried:\n");
            s.push_str(&listed(&b.behind));
            s
        }
    };
    if b.capped {
        out.push_str("        note: a walk stopped at its cap, so these counts may overstate\n");
    }
    out
}

/// Commits, one per line, cut short with a count.
fn listed(commits: &[CommitRef]) -> String {
    let mut out = String::new();
    for c in commits.iter().take(COMMITS_SHOWN) {
        out.push_str(&format!("          {}\n", commit_line(c)));
    }
    if commits.len() > COMMITS_SHOWN {
        out.push_str(&format!(
            "          … and {} more\n",
            commits.len() - COMMITS_SHOWN
        ));
    }
    out
}

#[cfg(test)]
mod tests;
