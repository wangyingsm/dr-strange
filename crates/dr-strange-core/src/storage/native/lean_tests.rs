//! The native engine against the Lean model of its reads and its floor
//! (`verify/Drsg/Lsm.lean`, `verify/Drsg/Floor.lean`).
//!
//! Each scenario commits random puts and deletes into an engine that flushes
//! every commit into a run of its own, so compaction runs every few commits,
//! under random retention, reopens, crashes between compaction's unlinks, the
//! upgrade of a format-1 run staged before the first open, a restore into the
//! empty store, and replicated batches whose sequence jumps.
//! Then every key is read at every snapshot the engine admits, and each answer
//! must be the model's: the newest version at or below the snapshot in the
//! history the store stands for.
//!
//! The WAL scenarios (`verify/Drsg/Wal.lean`) commit under randomly armed
//! torn-write, fsync and rollback faults, and reopen: each commit's verdict and
//! what each reopen holds must be the model's.

use super::*;
use crate::lean_oracle::{Rng, agree, cases};

/// The keys a scenario writes.
const KEYS: u64 = 3;

/// Open the scenario's store, flushing every commit and under `retain`.
fn open(dir: &Path, retain: Option<u64>) -> NativeEngine {
    let e = NativeEngine::open_with_threshold(dir, 1).unwrap();
    e.set_retention(retain);
    e
}

/// A random retention: none, or a window of one to four commits.
fn retention(rng: &mut Rng) -> Option<u64> {
    match rng.below(5) {
        0 => None,
        n => Some(n),
    }
}

/// Stage a format-1 run holding commits 1 to 7, the commit `write_v1` stamps,
/// and record its versions.
fn stage_v1(rng: &mut Rng, dir: &Path, history: &mut Vec<String>) {
    let mut entries: std::collections::BTreeMap<MemKey, Op> = Default::default();
    for seq in 1..=7 {
        let key = rng.below(KEYS) as u8;
        let value = (rng.below(4) != 0).then(|| rng.below(256) as u8);
        let op = value.map_or(Op::Del, |v| Op::Put(vec![v]));
        entries.insert(
            (TableId::Nodes as u8, vec![key], std::cmp::Reverse(seq)),
            op,
        );
        let v = value.map_or("-".to_string(), |v| v.to_string());
        history.push(format!("{key}:{seq}:{v}"));
    }
    sst::tests::write_v1(&dir.join("sst-000001"), &entries, 0);
}

/// Replace the history with a source's, committed below `c`, and add a batch
/// at `c` writing every key, as a restore or a master's restore lands it.
fn source(rng: &mut Rng, c: u64, history: &mut Vec<String>) -> Vec<(u8, Option<u8>)> {
    history.clear();
    for seq in 1..c {
        let key = rng.below(KEYS);
        let v = match rng.below(4) {
            0 => "-".to_string(),
            _ => rng.below(256).to_string(),
        };
        history.push(format!("{key}:{seq}:{v}"));
    }
    (0..KEYS as u8)
        .map(|key| {
            let value = (rng.below(4) != 0).then(|| rng.below(256) as u8);
            let v = value.map_or("-".to_string(), |v| v.to_string());
            history.push(format!("{key}:{c}:{v}"));
            (key, value)
        })
        .collect()
}

/// Restore into the empty store as `Database::restore` does: the snapshot
/// lands at `c`, and history starts there.
fn restore(rng: &mut Rng, e: &NativeEngine, history: &mut Vec<String>) {
    let c = 2 + rng.below(6);
    let mut w = e.begin_write_unchecked().unwrap();
    for (key, value) in source(rng, c, history) {
        match value {
            Some(v) => w.put(TableId::Nodes, &[key], &[v]).unwrap(),
            None => w.delete(TableId::Nodes, &[key]).unwrap(),
        }
    }
    w.commit_at_least(c).unwrap();
    e.raise_reclaimed(e.committed_seq()).unwrap();
}

/// Apply the batch a master sends after it restores a snapshot: its sequence
/// jumps past the next.
fn jump(rng: &mut Rng, e: &NativeEngine, history: &mut Vec<String>) {
    let c = e.committed_seq() + 2 + rng.below(4);
    let ops = source(rng, c, history)
        .into_iter()
        .map(|(key, value)| ReplicatedOp {
            table: TableId::Nodes,
            key: vec![key],
            value: value.map(|v| vec![v]),
        })
        .collect();
    e.apply_replicated(ReplicatedBatch { seq: c, ops }).unwrap();
}

/// Read every key at every snapshot `e` admits, adding each read and the
/// engine's answer to it.
fn read_all(
    e: &NativeEngine,
    history: &[String],
    requests: &mut Vec<String>,
    rust: &mut Vec<String>,
) {
    let versions = history.join(" ");
    for s in e.retained_floor()..=e.committed_seq() {
        let at = e.begin_read_at(s).unwrap();
        for key in 0..KEYS as u8 {
            let got = at.get(TableId::Nodes, &[key]).unwrap();
            requests.push(format!("read {key} {s} {versions}"));
            rust.push(got.map_or("none".to_string(), |v| v[0].to_string()));
        }
    }
}

/// Run one scenario, reading everything after each reopen and at the end.
fn scenario(rng: &mut Rng, requests: &mut Vec<String>, rust: &mut Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let mut history = Vec::new();
    // Before compaction merges it away: four more runs and it would.
    let mut upgrade_at = None;
    if rng.below(2) == 0 {
        stage_v1(rng, dir.path(), &mut history);
        upgrade_at = Some(1 + rng.below(3));
    }
    let mut retain = retention(rng);
    let mut e = open(dir.path(), retain);
    if upgrade_at.is_none() && rng.below(2) == 0 {
        restore(rng, &e, &mut history);
        read_all(&e, &history, requests, rust);
    }
    for step in 0..24 {
        if upgrade_at == Some(step) {
            e.upgrade_runs().unwrap();
            drop(e);
            e = open(dir.path(), retain);
            read_all(&e, &history, requests, rust);
            continue;
        }
        match rng.below(12) {
            0 => {
                drop(e);
                retain = retention(rng);
                e = open(dir.path(), retain);
                read_all(&e, &history, requests, rust);
            }
            1 => e
                .unlink_fault
                .arm(rng.below(COMPACTION_TRIGGER as u64 + 2) as usize),
            2 => {
                jump(rng, &e, &mut history);
                read_all(&e, &history, requests, rust);
            }
            _ => {
                let key = rng.below(KEYS) as u8;
                let value = (rng.below(4) != 0).then(|| rng.below(256) as u8);
                let mut w = e.begin_write().unwrap();
                match value {
                    Some(v) => w.put(TableId::Nodes, &[key], &[v]).unwrap(),
                    None => w.delete(TableId::Nodes, &[key]).unwrap(),
                }
                w.commit().unwrap();
                let seq = e.committed_seq();
                let v = value.map_or("-".to_string(), |v| v.to_string());
                history.push(format!("{key}:{seq}:{v}"));
                if e.last_maintenance_error().is_some() {
                    drop(e);
                    e = open(dir.path(), retain);
                    read_all(&e, &history, requests, rust);
                }
            }
        }
    }
    read_all(&e, &history, requests, rust);
}

#[test]
fn reads_agree_with_the_lean_model() {
    let mut rng = Rng::seeded(0x0B1_0B2);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(40) {
        scenario(&mut rng, &mut requests, &mut rust);
    }
    agree(&requests, &rust);
}

/// Run one WAL scenario: commits under randomly armed seams and reopens, each
/// answering as the `wal` request of the Lean model does.
fn wal_scenario(rng: &mut Rng, requests: &mut Vec<String>, rust: &mut Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let mut e = NativeEngine::open(dir.path()).unwrap();
    let (mut steps, mut answers) = (Vec::new(), Vec::new());
    let mut commits = 0u16;
    let total = 8 + rng.below(12);
    for i in 0..=total {
        if i == total || rng.below(6) == 0 {
            drop(e);
            e = NativeEngine::open(dir.path()).unwrap();
            let at = e.begin_read_at(e.committed_seq()).unwrap();
            let held: Vec<String> = (0..commits)
                .filter(|n| at.get(TableId::Nodes, &n.to_be_bytes()).unwrap().is_some())
                .map(|n| n.to_string())
                .collect();
            drop(at);
            steps.push("o".to_string());
            answers.push(format!("r{}", held.join(",")));
            continue;
        }
        let mut arm = |fault: &test_hooks::Fault| {
            let on = rng.below(4) == 0;
            if on {
                fault.arm();
            }
            u8::from(on)
        };
        let (t, f, r) = (
            arm(&e.wal_torn_fault),
            arm(&e.wal_fsync_fault),
            arm(&e.wal_rollback_fault),
        );
        steps.push(format!("c{t}{f}{r}"));
        let mut w = e.begin_write().unwrap();
        w.put(TableId::Nodes, &commits.to_be_bytes(), &[1]).unwrap();
        answers.push(if w.commit().is_ok() { "ok" } else { "err" }.to_string());
        commits += 1;
    }
    requests.push(format!("wal {}", steps.join(" ")));
    rust.push(answers.join(" "));
}

#[test]
fn wal_replay_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0x0B3);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(200) {
        wal_scenario(&mut rng, &mut requests, &mut rust);
    }
    agree(&requests, &rust);
}
