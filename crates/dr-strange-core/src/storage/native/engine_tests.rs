//! The native engine end to end: commit durability, the WAL's torn-tail
//! replay, flush and compaction, and the crash windows around them.

use super::*;
use std::sync::mpsc;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("drsg-native-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn commit(e: &NativeEngine, key: &[u8], value: &[u8]) -> u64 {
    let mut w = e.begin_write().unwrap();
    w.put(TableId::Nodes, key, value).unwrap();
    let seq = w.snapshot + 1;
    w.commit().unwrap();
    seq
}

fn get(e: &NativeEngine, key: &[u8]) -> Option<Vec<u8>> {
    e.begin_read().unwrap().get(TableId::Nodes, key).unwrap()
}

/// Every version of `key` across the on-disk runs, newest first.
fn sst_versions(e: &NativeEngine, key: &[u8]) -> Vec<u64> {
    let store = e.store.read().unwrap_or_else(|e| e.into_inner());
    let mut all = BTreeMap::new();
    for run in &store.ssts {
        all.extend(run.entries().map(|e| e.unwrap()));
    }
    all.keys()
        .filter(|(_, k, _)| k == key)
        .map(|(_, _, Reverse(s))| *s)
        .collect()
}

#[test]
fn a_small_retention_window_reclaims_versions_below_it_on_compaction() {
    let dir = Dir::new("retention");
    // 1-byte threshold: every commit becomes its own SST, so the fifth
    // trips compaction (`> COMPACTION_TRIGGER` runs).
    let e = NativeEngine::open_with_threshold(&dir.0, 1).unwrap();
    e.set_retention(Some(2));
    let mut last = 0;
    for i in 1..=6u8 {
        last = commit(&e, b"k", &[i]);
    }
    let floor = last - 2;
    // The compaction ran at commit 5 with floor 3: versions 1 and 2 were
    // below what any reader (or retention) could reach.
    let versions = sst_versions(&e, b"k");
    assert!(
        !versions.contains(&1) && !versions.contains(&2),
        "versions below the retention floor must be reclaimed, got {versions:?}"
    );
    assert!(
        versions.contains(&(last - 1)) && versions.contains(&last),
        "recent versions stay, got {versions:?}"
    );
    // What retention promises is still readable.
    let at = e.begin_read_at(floor).unwrap();
    assert_eq!(
        at.get(TableId::Nodes, b"k").unwrap(),
        Some(vec![floor as u8])
    );
    assert!(matches!(
        e.begin_read_at(floor - 1),
        Err(Error::InvalidArgument(_))
    ));
    assert_eq!(get(&e, b"k"), Some(vec![6]));
}

/// Compaction GCs a key whose put sits in an old run and whose tombstone in a
/// newer one. A crash part-way through unlinking the merged runs must never
/// leave the put standing without the tombstone that shadowed it.
/// Versions a compaction reclaimed stay unreadable when retention is widened
/// afterwards, or when the store is reopened without it: a snapshot below them
/// is refused rather than served without the versions it needs.
#[test]
fn a_snapshot_a_compaction_reclaimed_stays_refused() {
    let dir = Dir::new("reclaimed");
    {
        let e = NativeEngine::open_with_threshold(&dir.0, 1).unwrap();
        e.set_retention(Some(2));
        for i in 1..=6u8 {
            commit(&e, b"k", &[i]);
        }
        e.set_retention(None);
        assert!(
            e.begin_read_at(1).is_err(),
            "widened retention readmitted a reclaimed snapshot"
        );
    }
    let e = NativeEngine::open(&dir.0).unwrap();
    assert!(
        e.begin_read_at(1).is_err(),
        "a reopen readmitted a reclaimed snapshot"
    );
    assert_eq!(e.retained_floor(), 3);
    let at = e.begin_read_at(3).unwrap();
    assert_eq!(at.get(TableId::Nodes, b"k").unwrap(), Some(vec![3]));
}

#[test]
fn a_crash_between_compaction_unlinks_never_resurrects_a_deleted_key() {
    for crash_after in 0..=COMPACTION_TRIGGER {
        let dir = Dir::new(&format!("unlink-{crash_after}"));
        {
            // 1-byte threshold: each commit is its own run, the fifth compacts.
            let e = NativeEngine::open_with_threshold(&dir.0, 1).unwrap();
            e.set_retention(Some(1));
            commit(&e, b"k", b"1");
            let mut w = e.begin_write().unwrap();
            w.delete(TableId::Nodes, b"k").unwrap();
            w.commit().unwrap();
            commit(&e, b"a", b"1");
            commit(&e, b"b", b"1");
            e.unlink_fault.arm(crash_after);
            commit(&e, b"c", b"1");
            assert!(sst_versions(&e, b"k").is_empty(), "the compaction GC'd k");
        }
        let e = NativeEngine::open(&dir.0).unwrap();
        assert_eq!(
            get(&e, b"k"),
            None,
            "k came back after {crash_after} unlink(s)"
        );
    }
}

fn try_commit(e: &NativeEngine, key: &[u8], value: &[u8]) -> Result<u64> {
    let mut w = e.begin_write()?;
    w.put(TableId::Nodes, key, value)?;
    let seq = w.snapshot + 1;
    w.commit().map(|()| seq)
}

/// A commit whose WAL append tore part-way fails, and the commits after it
/// survive a reopen rather than being stranded behind the torn record.
#[test]
fn a_torn_wal_append_strands_no_later_commit() {
    let dir = Dir::new("wal-torn-append");
    {
        let e = NativeEngine::open(&dir.0).unwrap();
        commit(&e, b"a", b"1");
        e.wal_torn_fault.arm();
        assert!(try_commit(&e, b"b", b"2").is_err());
        assert_eq!(get(&e, b"b"), None);
        assert_eq!(try_commit(&e, b"c", b"3").unwrap(), 2);
    }
    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(get(&e, b"a"), Some(b"1".to_vec()));
    assert_eq!(get(&e, b"b"), None, "the failed commit");
    assert_eq!(get(&e, b"c"), Some(b"3".to_vec()), "the commit after it");
    assert_eq!(e.committed_seq(), 2);
}

/// A commit whose fsync failed was reported failed, so a reopen must not
/// replay it — nor two records under one sequence.
#[test]
fn a_commit_whose_fsync_failed_is_not_replayed() {
    let dir = Dir::new("wal-fsync-fail");
    {
        let e = NativeEngine::open(&dir.0).unwrap();
        commit(&e, b"a", b"1");
        e.wal_fsync_fault.arm();
        assert!(try_commit(&e, b"b", b"2").is_err());
        assert_eq!(try_commit(&e, b"c", b"3").unwrap(), 2);
    }
    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(get(&e, b"b"), None, "a commit reported failed came back");
    assert_eq!(get(&e, b"c"), Some(b"3".to_vec()));
    assert_eq!(e.committed_seq(), 2);
}

/// When a failed append cannot be cut back out, later writes are refused
/// rather than appended behind it, and a reopen recovers what was committed.
#[test]
fn a_wal_that_cannot_be_rolled_back_refuses_writes_until_reopen() {
    let dir = Dir::new("wal-rollback-fail");
    {
        let e = NativeEngine::open(&dir.0).unwrap();
        commit(&e, b"a", b"1");
        e.wal_torn_fault.arm();
        e.wal_rollback_fault.arm();
        assert!(try_commit(&e, b"b", b"2").is_err());
        assert!(matches!(try_commit(&e, b"c", b"3"), Err(Error::Corrupt(_))));
    }
    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(get(&e, b"a"), Some(b"1".to_vec()));
    assert_eq!(e.committed_seq(), 1);
    assert_eq!(try_commit(&e, b"c", b"3").unwrap(), 2);
}

#[test]
fn a_torn_wal_tail_is_ignored_and_earlier_commits_survive() {
    let dir = Dir::new("torn");
    {
        let e = NativeEngine::open(&dir.0).unwrap();
        commit(&e, b"a", b"1");
        commit(&e, b"b", b"2");
    }
    // A crash mid-append: a header promising 100 body bytes, of which only
    // a handful made it to disk.
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(dir.0.join("wal"))
            .unwrap();
        f.write_all(&100u32.to_le_bytes()).unwrap();
        f.write_all(&0xdead_beefu32.to_le_bytes()).unwrap();
        f.write_all(b"partial").unwrap();
    }
    let torn_len = std::fs::metadata(dir.0.join("wal")).unwrap().len();

    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(e.committed_seq(), 2, "both intact commits replayed");
    assert_eq!(get(&e, b"a"), Some(b"1".to_vec()));
    assert_eq!(get(&e, b"b"), Some(b"2".to_vec()));
    assert!(
        std::fs::metadata(dir.0.join("wal")).unwrap().len() < torn_len,
        "the torn tail is cut so the next append starts on a record boundary"
    );

    // Writing after recovery appends cleanly, and a second reopen sees
    // everything.
    commit(&e, b"c", b"3");
    drop(e);
    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(e.committed_seq(), 3);
    assert_eq!(get(&e, b"c"), Some(b"3".to_vec()));
}

/// The byte offset where each WAL record of `bytes` starts.
fn record_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut pos = 0;
    while let Some((_, end)) = record_at(bytes, pos) {
        starts.push(pos);
        pos = end;
    }
    starts
}

/// Replay the WAL at `dir` into a fresh store, without opening the engine.
fn replay_of(dir: &Path) -> Replayed {
    let mut file = File::open(dir.join("wal")).unwrap();
    replay(&mut file, &mut Store::default()).unwrap()
}

/// A store of four one-key commits, its WAL's bytes, and where each record starts.
fn four_commits(name: &str) -> (Dir, PathBuf, Vec<u8>, Vec<usize>) {
    let dir = Dir::new(name);
    {
        let e = NativeEngine::open(&dir.0).unwrap();
        for key in [b"a", b"b", b"c", b"d"] {
            commit(&e, key, b"v");
        }
    }
    let wal = dir.0.join("wal");
    let intact = std::fs::read(&wal).unwrap();
    let starts = record_starts(&intact);
    assert_eq!(starts.len(), 4);
    (dir, wal, intact, starts)
}

#[test]
fn a_torn_tail_strands_nothing_and_damage_before_the_end_counts_what_it_strands() {
    let (dir, wal, intact, starts) = four_commits("stranded");

    // Torn: the last record cut short, as a crash mid-append leaves it.
    std::fs::write(&wal, &intact[..intact.len() - 3]).unwrap();
    let torn = replay_of(&dir.0);
    assert_eq!((torn.valid, torn.stranded), (starts[3] as u64, 0));

    // Damaged: one byte flipped in the second record's body.
    let mut damaged = intact.clone();
    damaged[starts[1] + 10] ^= 0xff;
    std::fs::write(&wal, &damaged).unwrap();
    let replayed = replay_of(&dir.0);
    assert_eq!(
        (replayed.valid, replayed.stranded),
        (starts[1] as u64, 2),
        "the third and fourth records are intact behind the damage"
    );

    // The default truncates there: the stranded commits are gone.
    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(e.committed_seq(), 1);
    assert_eq!(get(&e, b"d"), None);
}

#[test]
fn a_refusing_open_keeps_stranded_commits_and_still_accepts_a_torn_tail() {
    let (dir, wal, intact, starts) = four_commits("refuse");
    let mut damaged = intact.clone();
    damaged[starts[1] + 10] ^= 0xff;
    std::fs::write(&wal, &damaged).unwrap();

    // Refusing leaves the WAL exactly as found, stranded commits and all.
    let err = NativeEngine::open_with(&dir.0, WalRecovery::RefuseIntact)
        .err()
        .expect("intact commits follow the damage");
    assert!(
        matches!(&err, Error::Corrupt(m) if m.contains("2 intact commit(s)")),
        "{err}"
    );
    assert_eq!(std::fs::read(&wal).unwrap(), damaged);

    // A torn tail is not refused: a crash leaves exactly that.
    std::fs::write(&wal, &intact[..intact.len() - 3]).unwrap();
    let e = NativeEngine::open_with(&dir.0, WalRecovery::RefuseIntact).unwrap();
    assert_eq!(e.committed_seq(), 3);
}

#[test]
fn wal_record_len_rejects_a_body_the_prefix_cannot_describe() {
    assert_eq!(wal_record_len(0).unwrap(), 0);
    assert_eq!(wal_record_len(MAX_WAL_RECORD_LEN).unwrap(), u32::MAX);
    #[cfg(target_pointer_width = "64")]
    {
        // Without the check this would wrap to 0 and write a record whose
        // prefix lies about its body.
        let err = wal_record_len(MAX_WAL_RECORD_LEN + 1).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
        let err = wal_record_len(1 << 33).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
    }
}

#[test]
fn a_commit_is_ok_once_durable_even_when_the_flush_it_triggers_fails() {
    // A commit's batch is durable (WAL fsync) and visible (published) before
    // any flush runs, so a flush failure must not turn into an `Err` that a
    // caller reads as "nothing landed". The SST write is failed through the
    // injection seam rather than directory permissions, which root ignores
    // and non-unix lacks: the WAL is already open, so its append + fsync
    // is unaffected — the shape of a disk that still takes the log but
    // refuses a new file.
    let dir = Dir::new("maint");
    let e = NativeEngine::open_with_threshold(&dir.0, 1).unwrap();
    commit(&e, b"a", b"1");
    assert_eq!(e.last_maintenance_error(), None);

    e.sst_write_fault.arm();
    let mut w = e.begin_write().unwrap();
    w.put(TableId::Nodes, b"b", b"2").unwrap();
    w.commit()
        .expect("the batch is durable and published; commit is Ok");
    assert_eq!(get(&e, b"b"), Some(b"2".to_vec()), "published");
    assert_eq!(e.committed_seq(), 2);
    let err = e
        .last_maintenance_error()
        .expect("the failed flush is remembered");
    assert!(err.contains("injected fault"), "{err}");
    {
        let store = e.store.read().unwrap_or_else(|e| e.into_inner());
        assert!(!store.mem.is_empty(), "the memtable stays for the retry");
        assert_eq!(store.ssts.len(), 1, "only the first commit's run exists");
    }

    // Once the cause clears, the next commit retries maintenance and
    // the slot resets.
    commit(&e, b"c", b"3");
    assert_eq!(e.last_maintenance_error(), None);
    let store = e.store.read().unwrap_or_else(|e| e.into_inner());
    assert!(
        store.mem.is_empty(),
        "the retried flush emptied the memtable"
    );
    assert_eq!(store.ssts.len(), 2);
    drop(store);

    // And nothing was lost across a reopen.
    drop(e);
    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(get(&e, b"b"), Some(b"2".to_vec()));
    assert_eq!(get(&e, b"c"), Some(b"3".to_vec()));
}

#[test]
fn commits_after_a_failed_wal_truncation_fsync_start_at_offset_zero() {
    // The flush cuts the WAL once its SST is durable. If the fsync of that
    // cut fails, the commit that triggered the flush is still Ok and the
    // engine keeps taking commits — so the write cursor must already be
    // at 0, or every later batch lands behind a hole of zeros that replay
    // reads as an empty torn tail and the next open discards.
    let dir = Dir::new("wal-cursor");
    // Threshold so that one big value flushes and a small one does not.
    let e = NativeEngine::open_with_threshold(&dir.0, 64).unwrap();
    e.wal_sync_fault.arm();
    commit(&e, b"big", &[7u8; 128]); // flushes; the truncate's fsync fails
    let err = e
        .last_maintenance_error()
        .expect("the failed truncation fsync is remembered");
    assert!(err.contains("injected fault"), "{err}");
    assert_eq!(get(&e, b"big"), Some(vec![7u8; 128]));

    commit(&e, b"small", b"v"); // no flush: lives only in the WAL
    assert_eq!(e.last_maintenance_error(), None);
    {
        let mut f = e.wal.lock().unwrap_or_else(|e| e.into_inner());
        let len = f.metadata().unwrap().len();
        let mut head = [0u8; 4];
        f.seek(SeekFrom::Start(0)).unwrap();
        f.read_exact(&mut head).unwrap();
        f.seek(SeekFrom::End(0)).unwrap();
        assert!(
            len < 64,
            "the WAL holds one small record, not a hole: {len}"
        );
        assert_ne!(head, [0u8; 4], "the record's length prefix is at offset 0");
    }

    drop(e);
    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(get(&e, b"big"), Some(vec![7u8; 128]), "from the run");
    assert_eq!(
        get(&e, b"small"),
        Some(b"v".to_vec()),
        "the commit after the failed fsync survives a reopen"
    );
    assert_eq!(e.committed_seq(), 2);
}

#[test]
fn a_reader_is_served_while_a_flush_writes_its_sst() {
    // The flush's write+fsync used to run under the store write lock, so
    // every reader stalled for the whole of it. Park a flush right after
    // its SST write (the point where that lock used to be held) and check
    // a reader on another thread completes — and sees the just-committed
    // value — while the flush is parked.
    let dir = Dir::new("flush-readers");
    let e = Arc::new(NativeEngine::open_with_threshold(&dir.0, 1).unwrap());
    let gate = Arc::new(std::sync::Barrier::new(2));
    let parked = e.flush_pause.arm(gate.clone());

    let writer = {
        let e = e.clone();
        std::thread::spawn(move || commit(&e, b"k", b"v")) // parks inside its flush
    };
    // Learn the flush is parked without taking any store lock ourselves
    // (that would hang, not fail, if the flush still held the writer).
    parked
        .recv_timeout(Duration::from_secs(5))
        .expect("the commit reached its flush");

    let (rtx, rrx) = mpsc::channel();
    {
        let e = e.clone();
        std::thread::spawn(move || {
            rtx.send(get(&e, b"k")).unwrap();
        });
    }
    let read = rrx.recv_timeout(Duration::from_secs(2));
    gate.wait(); // release the flush whatever happened, so nothing hangs
    assert_eq!(writer.join().unwrap(), 1);
    assert_eq!(
        read.ok(),
        Some(Some(b"v".to_vec())),
        "a reader must not wait on a flush's I/O"
    );
    // And the flush completed normally once released.
    let store = e.store.read().unwrap_or_else(|e| e.into_inner());
    assert!(store.mem.is_empty() && store.ssts.len() == 1);
}

#[test]
fn the_wal_observer_runs_outside_its_slots_mutex() {
    // An observer that blocks (a slow subscriber) must not wedge
    // `set_wal_observer`, which previously waited on the same mutex the
    // observer was invoked under.
    let dir = Dir::new("observer");
    let e = Arc::new(NativeEngine::open(&dir.0).unwrap());
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let go_rx = Mutex::new(go_rx);
    e.set_wal_observer(Some(Arc::new(move |_batch| {
        let _ = entered_tx.send(());
        let _ = go_rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
    })));

    let committer = {
        let e = e.clone();
        std::thread::spawn(move || commit(&e, b"a", b"1"))
    };
    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the observer is reached");

    // While the observer is parked mid-callback, re-registering must go
    // through; the deadline is what turns the old deadlock into a failure.
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let swapper = {
        let e = e.clone();
        std::thread::spawn(move || {
            e.set_wal_observer(None);
            let _ = done_tx.send(());
        })
    };
    let swapped = done_rx.recv_timeout(Duration::from_secs(5)).is_ok();
    // Release the observer either way so the threads can be joined.
    let _ = go_tx.send(());
    committer.join().unwrap();
    swapper.join().unwrap();
    assert!(
        swapped,
        "set_wal_observer blocked behind a running observer"
    );
    assert_eq!(get(&e, b"a"), Some(b"1".to_vec()));
}

/// The upgrade writes an old run's rewrite under a new, higher number. Read
/// back after a reopen it must still sit below the newer runs, or its stale
/// values shadow theirs.
#[test]
fn an_upgraded_run_does_not_shadow_newer_runs_after_a_reopen() {
    let dir = Dir::new("upgrade-order");
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut entries: std::collections::BTreeMap<MemKey, Op> = Default::default();
    entries.insert(
        (TableId::Nodes as u8, b"k".to_vec(), std::cmp::Reverse(1)),
        Op::Put(b"old".to_vec()),
    );
    sst::tests::write_v1(&dir.0.join("sst-000001"), &entries, 0);
    {
        // 1-byte threshold: the commit is flushed into a run of its own.
        let e = NativeEngine::open_with_threshold(&dir.0, 1).unwrap();
        commit(&e, b"k", b"new");
        assert_eq!(e.upgrade_runs().unwrap(), 1);
        assert_eq!(get(&e, b"k"), Some(b"new".to_vec()));
    }
    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(get(&e, b"k"), Some(b"new".to_vec()), "the rewrite shadowed");
}

/// A store carrying a run from before block checksums existed: the upgrade
/// rewrites it, keeps every entry, and leaves the blocks checked — which is
/// the whole point, so the test corrupts one afterwards and expects an error
/// where the v1 run would have served the bytes.
#[test]
fn an_old_run_is_rewritten_with_checksums_and_keeps_its_entries() {
    let dir = Dir::new("upgrade");
    std::fs::create_dir_all(&dir.0).unwrap();

    // Stage a v1 run beside an empty store, as an older drsg would have left.
    let mut entries: std::collections::BTreeMap<MemKey, Op> = Default::default();
    for i in 0..200u32 {
        let key = format!("key-{i:06}").into_bytes();
        entries.insert(
            (TableId::Nodes as u8, key, std::cmp::Reverse(1)),
            Op::Put(vec![(i % 251) as u8; 120]),
        );
    }
    let legacy = dir.0.join("sst-000001");
    sst::tests::write_v1(&legacy, &entries, 0);

    let e = NativeEngine::open(&dir.0).unwrap();
    assert_eq!(e.legacy_runs(), 1, "the staged run is v1");
    let before: Vec<_> = {
        let store = e.store.read().unwrap();
        store.ssts[0].entries().collect::<Result<Vec<_>>>().unwrap()
    };

    assert_eq!(e.upgrade_runs().unwrap(), 1);
    assert_eq!(e.legacy_runs(), 0, "nothing is left in the old format");

    // Same entries, same order — a rewrite, not a merge.
    let after: Vec<_> = {
        let store = e.store.read().unwrap();
        store.ssts[0].entries().collect::<Result<Vec<_>>>().unwrap()
    };
    assert_eq!(before, after);
    assert_eq!(after.len(), 200);

    // A second pass has nothing to do.
    assert_eq!(e.upgrade_runs().unwrap(), 0);

    // The rewritten run is checked: corrupt a data block and the read fails
    // instead of handing back whatever the bytes decoded to.
    let path = {
        let store = e.store.read().unwrap();
        store.ssts[0].path.clone()
    };
    drop(e);
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes.len() / 4;
    for b in bytes[at..at + 64].iter_mut() {
        *b = b'A';
    }
    std::fs::write(&path, &bytes).unwrap();

    let e = NativeEngine::open(&dir.0).unwrap();
    let store = e.store.read().unwrap();
    let swept: Result<Vec<_>> = store.ssts[0].entries().collect();
    match swept {
        Err(Error::Corrupt(msg)) => assert!(msg.contains("crc"), "{msg}"),
        other => panic!("corruption went unreported: {:?}", other.map(|v| v.len())),
    }
}

/// The table-driven CRC must agree with the bitwise one it replaced, byte for
/// byte, or every SST and WAL frame written before the change would fail
/// verification after it. The reference is the old implementation, kept here
/// as the thing the claim is held to.
#[test]
fn crc32_matches_the_bitwise_reference() {
    fn bitwise(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    // The standard check value for this polynomial, so the pair being equal
    // cannot be two implementations of the same mistake.
    assert_eq!(super::crc32(b"123456789"), 0xCBF4_3926);

    // Empty, every single byte, and lengths either side of a word boundary —
    // where a table-driven loop would differ if it mishandled a tail.
    let mut cases: Vec<Vec<u8>> = vec![Vec::new()];
    cases.extend((0u8..=255).map(|b| vec![b]));
    for len in [
        1usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 63, 64, 65, 1021, 4096,
    ] {
        cases.push(
            (0..len)
                .map(|i| (i as u8).wrapping_mul(31).wrapping_add(7))
                .collect(),
        );
    }
    for bytes in &cases {
        assert_eq!(
            super::crc32(bytes),
            bitwise(bytes),
            "the two disagree on {} bytes",
            bytes.len()
        );
    }
}

/// Every file of the store at `dir` but its lock, by name.
fn files_of(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name() != "LOCK")
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(entry.path()).unwrap())
        })
        .collect()
}

/// A fresh store directory holding exactly `files`.
fn store_of(name: &str, files: &BTreeMap<String, Vec<u8>>) -> Dir {
    let dir = Dir::new(name);
    std::fs::create_dir_all(&dir.0).unwrap();
    for (file, bytes) in files {
        std::fs::write(dir.0.join(file), bytes).unwrap();
    }
    dir
}

/// Commit `key` on another thread and hold the flush it triggers right after
/// its run is renamed into place; `files_of` the store at that instant, then
/// let the commit finish.
fn files_mid_flush(e: &Arc<NativeEngine>, key: &'static [u8]) -> BTreeMap<String, Vec<u8>> {
    let gate = Arc::new(std::sync::Barrier::new(2));
    let parked = e.flush_pause.arm(gate.clone());
    let writer = {
        let e = e.clone();
        std::thread::spawn(move || commit(&e, key, b"v"))
    };
    let held = parked.recv_timeout(Duration::from_secs(5));
    let files = held.is_ok().then(|| files_of(&e.dir));
    gate.wait();
    writer.join().unwrap();
    files.expect("the commit reached its flush")
}

#[test]
fn a_crash_anywhere_in_a_flush_reopens_to_every_commit() {
    let dir = Dir::new("flush-windows");
    {
        let e = NativeEngine::open_with_threshold(&dir.0, usize::MAX).unwrap();
        for key in [b"a", b"b", b"c"] {
            commit(&e, key, b"v");
        }
    }
    let e = Arc::new(NativeEngine::open_with_threshold(&dir.0, 1).unwrap());
    let renamed = files_mid_flush(&e, b"d");
    drop(e);
    let cut = files_of(&dir.0);

    // Mid-write: half the run in its temp file, the WAL still whole.
    let run = renamed
        .keys()
        .find(|f| f.starts_with("sst-"))
        .unwrap()
        .clone();
    let mut writing = renamed.clone();
    let bytes = writing.remove(&run).unwrap();
    writing.insert(format!("{run}.tmp"), bytes[..bytes.len() / 2].to_vec());

    for (window, files) in [("writing", &writing), ("renamed", &renamed), ("cut", &cut)] {
        let store = store_of(&format!("flush-{window}"), files);
        {
            let e = NativeEngine::open_with_threshold(&store.0, 1).unwrap();
            assert_eq!(e.committed_seq(), 4, "{window}");
            for key in [b"a", b"b", b"c", b"d"] {
                assert_eq!(get(&e, key), Some(b"v".to_vec()), "{window}");
            }
            // The next flush claims the number the crash left unclaimed.
            commit(&e, b"e", b"v");
        }
        let e = NativeEngine::open(&store.0).unwrap();
        assert_eq!(get(&e, b"e"), Some(b"v".to_vec()), "{window}");
        assert!(
            !files_of(&store.0).keys().any(|f| f.ends_with(".tmp")),
            "{window}: a temp file outlived the flush that reused its name"
        );
    }
}

#[test]
fn a_crash_anywhere_in_a_compaction_reopens_to_every_commit() {
    let dir = Dir::new("compact-windows");
    let e = Arc::new(NativeEngine::open_with_threshold(&dir.0, 1).unwrap());
    commit(&e, b"k1", b"v");
    commit(&e, b"k2", b"v");
    {
        // A tombstone in a newer run over a put in an older one: the shape
        // the newest-first unlink order exists to protect.
        let mut w = e.begin_write().unwrap();
        w.delete(TableId::Nodes, b"k1").unwrap();
        w.commit().unwrap();
    }
    commit(&e, b"k3", b"v");
    // The fifth run trips the compaction; hold the flush that writes it.
    let flushed = files_mid_flush(&e, b"k4");
    drop(e);
    let merged = files_of(&dir.0);
    let merged_run = merged
        .keys()
        .find(|f| f.starts_with("sst-"))
        .unwrap()
        .clone();
    assert_eq!(merged.keys().filter(|f| f.starts_with("sst-")).count(), 1);

    // The merged run written beside all five, then the five unlinked newest
    // first, each step a state a crash can leave.
    let old: Vec<&String> = flushed.keys().filter(|f| f.starts_with("sst-")).collect();
    assert_eq!(old.len(), 5);
    let mut windows = vec![("flushed".to_string(), flushed.clone())];
    for kept in (0..=old.len()).rev() {
        let mut files: BTreeMap<String, Vec<u8>> = old[..kept]
            .iter()
            .map(|f| ((*f).clone(), flushed[*f].clone()))
            .collect();
        files.insert(merged_run.clone(), merged[&merged_run].clone());
        files.insert("wal".into(), merged["wal"].clone());
        windows.push((format!("{kept}-old-runs-left"), files));
    }

    for (window, files) in &windows {
        let store = store_of(&format!("compact-{window}"), files);
        {
            let e = NativeEngine::open_with_threshold(&store.0, 1).unwrap();
            assert_eq!(e.committed_seq(), 5, "{window}");
            assert_eq!(get(&e, b"k1"), None, "{window}: the delete holds");
            for key in [b"k2", b"k3", b"k4"] {
                assert_eq!(get(&e, key), Some(b"v".to_vec()), "{window}");
            }
            let before_delete = e.begin_read_at(2).unwrap();
            assert_eq!(
                before_delete.get(TableId::Nodes, b"k1").unwrap(),
                Some(b"v".to_vec()),
                "{window}: history below the delete"
            );
            commit(&e, b"k5", b"v");
        }
        let e = NativeEngine::open(&store.0).unwrap();
        assert_eq!(get(&e, b"k1"), None, "{window}, reopened");
        assert_eq!(get(&e, b"k5"), Some(b"v".to_vec()), "{window}, reopened");
    }
}
