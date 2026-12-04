//! Crash recovery on the native engine, part 2: a writer process killed with
//! SIGKILL at a random point (arch/01 §7).
//!
//! The test binary runs itself again as the writer (`crash_child`), which
//! commits one node per transaction — with an edge to the one before it, so a
//! half-applied commit would show — and prints `acked <i>` only once `commit`
//! has returned. The parent kills it, reopens, and checks every acknowledged
//! commit is there, at most the one in flight beyond it, each whole, and the
//! indexes rebuilt without the sidecars a killed process never writes.
//!
//! A kill loses no write the kernel already accepted, so this is the process
//! crash; a power loss, which can cut a write short, is `crash.rs`'s cut at
//! every byte. Its own binary because a fork briefly holds every lock file
//! the forking process has open: kept apart, and with [`FORK`] serializing
//! the parent's opens against its forks, no other test's open can meet one.

#![cfg(all(feature = "native-backend", unix))]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dr_strange_core::{Database, Language, Metric, PropDesc, PropValue, Properties, WalRecovery};

/// Held across each fork and each open the parent makes, so no fork copies
/// a lock the parent is about to need.
static FORK: Mutex<()> = Mutex::new(());

/// The node each commit writes, one per commit.
fn key(i: usize) -> String {
    format!("n{i}")
}

/// The environment variable that turns `crash_child` into the writer: the
/// database it writes.
const CHILD_DB: &str = "DRSG_CRASH_CHILD_DB";
/// The first node index the writer commits.
const CHILD_FROM: &str = "DRSG_CRASH_CHILD_FROM";
/// Bytes of unindexed padding each node carries.
const CHILD_PAD: &str = "DRSG_CRASH_CHILD_PAD";

/// A node's vector: far from every other node's, so its own is the nearest.
fn vector(i: usize) -> Vec<f32> {
    vec![i as f32, 1.0]
}

/// A word only node `i` carries in its indexed text.
fn word(i: usize) -> String {
    format!("token{i}")
}

/// The writer, when the parent runs this binary as one; a no-op otherwise.
#[test]
fn crash_child() {
    use std::io::Write;
    let Ok(path) = std::env::var(CHILD_DB) else {
        return;
    };
    let from: usize = std::env::var(CHILD_FROM).unwrap().parse().unwrap();
    let pad: usize = std::env::var(CHILD_PAD).unwrap().parse().unwrap();
    let db = Database::open(&path).unwrap();
    let plane = db.plane("startup").unwrap();
    let mut out = std::io::stdout().lock();
    let mut previous = from
        .checked_sub(1)
        .map(|i| plane.node_by_key(&key(i)).unwrap().unwrap().id);
    let mut i = from;
    loop {
        let props: Properties = [
            ("emb", PropValue::Vector(vector(i))),
            ("body", PropValue::Str(format!("{} common", word(i)))),
            ("pad", PropValue::Bytes(vec![7u8; pad])),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), PropDesc::new(value)))
        .collect();
        let mut txn = plane.write().unwrap();
        let node = txn.create_node_with_key(&key(i), &["N"], props).unwrap();
        if let Some(previous) = previous {
            txn.create_edge(previous, node, "NEXT", Properties::new())
                .unwrap();
        }
        txn.commit().unwrap();
        previous = Some(node);
        writeln!(out, "acked {i}").unwrap();
        out.flush().unwrap();
        i += 1;
    }
}

/// A small xorshift generator: enough spread for kill points, and a seed a
/// failure prints so the run can be repeated.
struct Jitter(u64);

impl Jitter {
    fn seeded() -> Self {
        let seed = std::env::var("DRSG_CRASH_SEED")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64)
            });
        eprintln!("crash seed {seed} (DRSG_CRASH_SEED repeats it)");
        Self(seed.max(1))
    }

    /// A number in `low..high`.
    fn next(&mut self, low: u64, high: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        low + self.0 % (high - low)
    }
}

/// How a kill test runs: rounds, the commits a round reaches before its kill,
/// and each node's padding.
struct Kills {
    rounds: usize,
    acks: (u64, u64),
    pad: usize,
}

/// Run the writer over a fresh database `kills.rounds` times, killing it each
/// time, and check the store after every kill. Returns the database's path.
fn kill_rounds(root: &Path, kills: &Kills) -> PathBuf {
    use std::io::BufRead;
    let path = root.join("db");
    {
        let _fork = FORK.lock().unwrap_or_else(|e| e.into_inner());
        let db = Database::open(&path).unwrap();
        let plane = db.plane("startup").unwrap();
        plane.ensure_vector_index("N", "emb", Metric::L2).unwrap();
        plane
            .ensure_keyword_index("N", "body", Language::English)
            .unwrap();
    }
    let rounds = std::env::var("DRSG_CRASH_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(kills.rounds);
    let mut jitter = Jitter::seeded();
    let mut from = 0usize;
    for round in 0..rounds {
        let target = jitter.next(kills.acks.0, kills.acks.1);
        let fork = FORK.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_child", "--nocapture", "--test-threads=1"])
            .env(CHILD_DB, &path)
            .env(CHILD_FROM, from.to_string())
            .env(CHILD_PAD, kills.pad.to_string())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        drop(fork);
        let (tx, rx) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut last = None;
            for line in std::io::BufReader::new(stdout).lines() {
                let Some(i) = line.unwrap().strip_prefix("acked ").map(str::to_string) else {
                    continue;
                };
                let i: usize = i.parse().unwrap();
                last = Some(i);
                let _ = tx.send(i);
            }
            last
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut acked = 0u64;
        while acked < target {
            match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(_) => acked += 1,
                Err(_) if std::time::Instant::now() > deadline => break,
                Err(_) if child.try_wait().unwrap().is_some() => break,
                Err(_) => {}
            }
        }
        // Land the kill anywhere in the commit that follows, not on a boundary.
        std::thread::sleep(std::time::Duration::from_micros(jitter.next(0, 3000)));
        let ran_on = child.try_wait().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let last = reader.join().unwrap();
        if let Some(status) = ran_on {
            let mut err = String::new();
            std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
            panic!(
                "round {round}: the writer exited on its own ({status}) before its kill:\n{err}"
            );
        }
        assert!(
            acked >= target,
            "round {round}: the writer stalled at {acked} acks"
        );

        from = check_after_kill(&path, last, from, round);
    }
    path
}

/// The store at `path` after a kill: every commit acknowledged up to `last`,
/// at most the one in flight after it, each whole, and the indexes answering
/// for the newest. Returns where the next writer starts.
fn check_after_kill(path: &Path, last: Option<usize>, from: usize, round: usize) -> usize {
    let _fork = FORK.lock().unwrap_or_else(|e| e.into_inner());
    // The killed writer's lock is gone with it; a refusing open also proves
    // the kill tore at most the last record.
    let db = Database::open_with(path, WalRecovery::RefuseIntact)
        .unwrap_or_else(|e| panic!("round {round}: reopen after the kill: {e}"));
    let plane = db.plane("startup").unwrap();
    // Each commit writes the next key, so the count and the newest key held
    // say which commits survived without reading every node back.
    let catalog = plane.catalog().unwrap();
    let held = catalog.node_count as usize;
    let acked = last.map_or(from, |i| i + 1);
    eprintln!("round {round}: {acked} acknowledged, {held} held");
    assert!(
        held == acked || held == acked + 1,
        "round {round}: {acked} commit(s) acknowledged, {held} held"
    );
    assert!(
        held == 0 || plane.node_by_key(&key(held - 1)).unwrap().is_some(),
        "round {round}: the newest commit held is not the last key written"
    );
    assert_eq!(
        catalog.edge_count as usize,
        held.saturating_sub(1),
        "round {round}: every commit is a node and its edge, or nothing"
    );
    if held > 0 {
        let newest = plane.node_by_key(&key(held - 1)).unwrap().unwrap().id;
        let near = plane
            .query()
            .vector_top_k(Some("N"), "emb", vector(held - 1), Metric::L2, 1)
            .ids()
            .unwrap();
        assert_eq!(near, vec![newest], "round {round}: the vector index");
        let hits = plane.keyword_search("N", "body", &word(held - 1), 1);
        assert_eq!(
            hits.first().map(|h| h.0),
            Some(newest),
            "round {round}: the keyword index"
        );
    }
    held
}

#[test]
fn a_writer_killed_at_any_point_loses_no_acknowledged_commit() {
    let root = tempfile::tempdir().unwrap();
    kill_rounds(
        root.path(),
        &Kills {
            rounds: 6,
            acks: (1, 40),
            pad: 0,
        },
    );
}

#[test]
fn a_writer_killed_across_flushes_and_compactions_loses_no_acknowledged_commit() {
    let root = tempfile::tempdir().unwrap();
    // 128 KiB a commit crosses the 4 MiB flush threshold every 32 commits:
    // two rounds of at least 90 write the five runs that trip a compaction,
    // and a kill lands in whichever flush or compaction is running. The
    // volume, not the count, is what costs time in a debug build.
    let path = kill_rounds(
        root.path(),
        &Kills {
            rounds: 2,
            acks: (90, 110),
            pad: 128 * 1024,
        },
    );
    let newest_run = std::fs::read_dir(&path)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            name.strip_prefix("sst-")?.parse::<u64>().ok()
        })
        .max();
    assert!(
        newest_run >= Some(5),
        "the rounds never reached a compaction (newest run {newest_run:?})"
    );
}
