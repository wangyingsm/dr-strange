//! Crash recovery on the native engine (arch/01 §6.1, §7): what a reopen makes
//! of a write-ahead log a crash or the disk left behind.
//!
//! A crash can only tear the last record — every commit is fsynced before the
//! next is written — so a cut at any byte must reopen to exactly the whole
//! commits before it. Damage anywhere else leaves intact commits behind it,
//! which a crash cannot do, and is truncated with a warning or refused.

#![cfg(feature = "native-backend")]

use std::path::{Path, PathBuf};

use dr_strange_core::{Database, Error, Properties, WalRecovery};

/// The node each commit in these tests writes, one per commit.
fn key(i: usize) -> String {
    format!("n{i}")
}

/// A database at `<root>/db` holding `commits` nodes, one commit each.
fn build(root: &Path, commits: usize) -> PathBuf {
    let path = root.join("db");
    let db = Database::open(&path).unwrap();
    let plane = db.plane("startup").unwrap();
    for i in 0..commits {
        let mut txn = plane.write().unwrap();
        txn.create_node_with_key(&key(i), &["N"], Properties::new())
            .unwrap();
        txn.commit().unwrap();
    }
    path
}

/// The byte offset where each WAL record ends, read from its length prefix.
fn record_ends(wal: &[u8]) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut pos = 0;
    while pos + 8 <= wal.len() {
        let len = u32::from_le_bytes(wal[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 8 + len;
        ends.push(pos);
    }
    assert_eq!(pos, wal.len(), "the WAL ends on a record boundary");
    ends
}

/// A fresh copy of the database at `path` whose WAL is `wal`.
fn with_wal(path: &Path, wal: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let copy = root.path().join("db");
    std::fs::create_dir(&copy).unwrap();
    for entry in std::fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
    }
    std::fs::write(copy.join("wal"), wal).unwrap();
    (root, copy)
}

/// Which of the first `commits` nodes the database at `path` holds.
fn present(db: &Database, commits: usize) -> Vec<bool> {
    let plane = db.plane("startup").unwrap();
    (0..commits)
        .map(|i| plane.node_by_key(&key(i)).unwrap().is_some())
        .collect()
}

/// The first `whole` nodes present and the rest absent.
fn prefix(whole: usize, commits: usize) -> Vec<bool> {
    (0..commits).map(|i| i < whole).collect()
}

const COMMITS: usize = 5;

#[test]
fn a_wal_cut_at_any_byte_reopens_to_exactly_the_whole_commits_before_it() {
    let built = tempfile::tempdir().unwrap();
    let path = build(built.path(), COMMITS);
    let wal = std::fs::read(path.join("wal")).unwrap();
    let ends = record_ends(&wal);
    // The node commits are the last records; whatever opening wrote precedes them.
    let first = ends.len() - COMMITS;
    let cut_from = ends[ends.len() - 3];

    for cut in cut_from..=wal.len() {
        let whole = ends[first..].iter().filter(|&&end| end <= cut).count();
        let (_root, copy) = with_wal(&path, &wal[..cut]);
        {
            // A torn tail is never mistaken for damage, at any byte.
            let db = Database::open_with(&copy, WalRecovery::RefuseIntact)
                .unwrap_or_else(|e| panic!("cut at {cut}: {e}"));
            assert_eq!(
                present(&db, COMMITS),
                prefix(whole, COMMITS),
                "cut at {cut}"
            );
            // The next commit appends on a record boundary.
            let plane = db.plane("startup").unwrap();
            let mut txn = plane.write().unwrap();
            txn.create_node_with_key("after", &["N"], Properties::new())
                .unwrap();
            txn.commit().unwrap();
        }
        let db = Database::open_with(&copy, WalRecovery::RefuseIntact).unwrap();
        assert_eq!(
            present(&db, COMMITS),
            prefix(whole, COMMITS),
            "cut at {cut}, reopened"
        );
        let plane = db.plane("startup").unwrap();
        assert!(
            plane.node_by_key("after").unwrap().is_some(),
            "cut at {cut}: the commit after recovery survives"
        );
    }
}

#[test]
fn a_byte_damaged_in_any_record_before_the_last_is_refused_or_truncated_there() {
    let built = tempfile::tempdir().unwrap();
    let path = build(built.path(), COMMITS);
    let wal = std::fs::read(path.join("wal")).unwrap();
    let ends = record_ends(&wal);
    let first = ends.len() - COMMITS;

    // Every byte of every node record but the last, header and body alike.
    for (n, record) in (first..ends.len() - 1).enumerate() {
        let start = if record == 0 { 0 } else { ends[record - 1] };
        for at in start..ends[record] {
            let mut damaged = wal.clone();
            damaged[at] ^= 0xff;
            let (_root, copy) = with_wal(&path, &damaged);

            let refused = Database::open_with(&copy, WalRecovery::RefuseIntact)
                .err()
                .unwrap_or_else(|| panic!("byte {at} of node record {n} was not refused"));
            assert!(matches!(refused, Error::Corrupt(_)), "byte {at}: {refused}");
            assert_eq!(
                std::fs::read(copy.join("wal")).unwrap(),
                damaged,
                "byte {at}: a refusal truncates nothing"
            );

            let db = Database::open(&copy).unwrap();
            assert_eq!(
                present(&db, COMMITS),
                prefix(n, COMMITS),
                "byte {at} of node record {n}: kept what precedes the damage"
            );
        }
    }
}
