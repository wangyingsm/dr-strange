//! Native LSM storage engine (arch/01 v2) — the hand-rolled alternative to
//! redb, selected by the `native-backend` feature.
//!
//! **Structure.** A write lands in the write-ahead log (durability) and a
//! versioned in-memory *memtable*. When the memtable grows past a threshold it
//! is flushed to an immutable, sorted **SST** file ([`sst`]) and the WAL is
//! rotated. A read merges the live memtable over the SSTs, newest run first.
//! On open, the SSTs are loaded and the (un-flushed) WAL tail is replayed.
//!
//! **MVCC by sequence number.** Each committed transaction gets one
//! monotonically increasing sequence; every version it writes is stamped with
//! it. A reader pins the latest committed sequence at `begin_read` and only
//! sees versions at or below it — so a reader opened before a commit keeps the
//! old value, holding no locks across its lifetime. (SSTs are immutable and, in
//! this phase, never removed, so an old snapshot's data is always reachable;
//! reclaiming SSTs no live reader needs is a later phase.)
//!
//! **Atomic, durable commit.** A whole transaction is one length-prefixed,
//! CRC32-checked WAL batch record, `fsync`ed before the memtable is published.
//! A flush writes its SST (temp file + fsync + rename) before truncating the
//! WAL, so a crash never loses committed data — at worst the next open replays
//! WAL records already captured in an SST, which is idempotent.
//!
//! The on-disk form is a **directory**: the WAL at `<path>/wal`, SSTs at
//! `<path>/sst-NNNNNN`.

mod sst;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use moka::sync::Cache;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, backend};
use crate::storage::engine::{
    KvPair, ReadTransaction, ReplicatedBatch, ReplicatedOp, StorageEngine, TableId, WalObserver,
    WriteTransaction, prefix_successor,
};

/// Serializes writers within one process, with an optional deadline.
///
/// A plain `Mutex<()>` would be shorter, but `std`'s has no timed acquire and
/// an unbounded one is a hazard as soon as several clients share a server
/// (arch/08 §4.2): a long `bulk_load` blocks every other writer with no way to
/// say why. A `Condvar` over a `held` flag gives the same mutual exclusion plus
/// a bound. Poisoning is ignored throughout — the flag is a plain `bool` that
/// no panic can leave torn, and refusing every future write because one writer
/// panicked would turn a transient bug into a dead database.
struct WriteGate {
    held: Mutex<bool>,
    free: Condvar,
}

impl WriteGate {
    fn new() -> Self {
        Self {
            held: Mutex::new(false),
            free: Condvar::new(),
        }
    }

    /// Take the writer slot, waiting at most `timeout` (`None` = forever).
    fn acquire(&self, timeout: Option<Duration>) -> Result<WriteGuard<'_>> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        match timeout {
            None => {
                while *held {
                    held = self.free.wait(held).unwrap_or_else(|e| e.into_inner());
                }
            }
            Some(limit) => {
                // Deadline, not a per-wait budget: a spurious wake-up must not
                // silently restart the clock and turn a bounded wait into an
                // unbounded one.
                let deadline = Instant::now() + limit;
                while *held {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(timed_out(limit));
                    }
                    let (guard, wait) = self
                        .free
                        .wait_timeout(held, left)
                        .unwrap_or_else(|e| e.into_inner());
                    held = guard;
                    // Re-check the flag rather than trusting the timeout flag
                    // alone: waking exactly as the slot frees is a success.
                    if wait.timed_out() && *held {
                        return Err(timed_out(limit));
                    }
                }
            }
        }
        *held = true;
        Ok(WriteGuard { gate: self })
    }
}

fn timed_out(limit: Duration) -> Error {
    Error::Timeout(format!(
        "waited {limit:?} for the write transaction slot; another writer still holds it. \
         Long-running writes (bulk_load, digest) hold it for their whole transaction."
    ))
}

/// Releases the writer slot on drop and wakes one waiter.
struct WriteGuard<'a> {
    gate: &'a WriteGate,
}

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        let mut held = self.gate.held.lock().unwrap_or_else(|e| e.into_inner());
        *held = false;
        // One waiter: the slot is exclusive, so waking the rest only to have
        // them re-sleep is wasted work.
        self.gate.free.notify_one();
    }
}

/// Shared cache of decoded-on-read SST data blocks, keyed by `(sst id, block
/// offset)` and byte-weighted, so repeated reads of a hot block skip the
/// `pread`. Ids are unique per engine instance (a monotonic counter), and the
/// cache is dropped with the engine, so a compacted-away run's entries age out.
pub(super) type BlockCache = Cache<(u64, u64), Arc<Vec<u8>>>;

/// Byte budget for the block cache.
const BLOCK_CACHE_BYTES: u64 = 32 * 1024 * 1024;

fn new_block_cache() -> Arc<BlockCache> {
    Arc::new(
        Cache::builder()
            .max_capacity(BLOCK_CACHE_BYTES)
            .weigher(|_k, v: &Arc<Vec<u8>>| v.len().min(u32::MAX as usize) as u32)
            .build(),
    )
}

/// Flush the memtable to an SST once its live bytes exceed this. SST + WAL then
/// bound memory and log growth; below it everything stays in the memtable.
const DEFAULT_FLUSH_THRESHOLD: usize = 4 * 1024 * 1024;

/// What an open does when intact commits follow damage in the WAL, which a
/// crash cannot cause: it tears only the last record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WalRecovery {
    /// Truncate at the damage, logging how many commits that discards.
    #[default]
    Truncate,
    /// Refuse to open with [`Error::Corrupt`], leaving the WAL as found.
    RefuseIntact,
}

/// Compact (merge all runs into one) once this many SSTs accumulate — bounds the
/// number of runs a read must consult and lets shadowed versions/tombstones be
/// reclaimed. A single-tier "merge everything" policy; leveled/size-tiered
/// compaction (less write amplification) is a later refinement.
const COMPACTION_TRIGGER: usize = 4;

/// A memtable entry: a value, or a tombstone marking a deletion.
#[derive(Debug, Clone, PartialEq)]
enum Op {
    Put(Vec<u8>),
    Del,
}

impl Op {
    /// The put value, or `None` for a tombstone — how a read reports "deleted".
    fn into_value(self) -> Option<Vec<u8>> {
        match self {
            Op::Put(v) => Some(v),
            Op::Del => None,
        }
    }

    /// Heap bytes this op's value pins (memtable size accounting).
    fn value_len(&self) -> usize {
        match self {
            Op::Put(v) => v.len(),
            Op::Del => 0,
        }
    }
}

/// Memtable key: `(table, user_key, Reverse(seq))`. `Reverse` orders a key's
/// versions newest-first, so the first version with `seq <= snapshot` in a
/// forward scan is the visible one.
type MemKey = (u8, Vec<u8>, Reverse<u64>);

/// The versioned memtable, the SSTs it has been flushed into, and the committed
/// high-water sequence — kept under one lock so a reader sees them consistently.
#[derive(Default)]
struct Store {
    mem: BTreeMap<MemKey, Op>,
    /// Approximate live byte size of `mem`, for the flush threshold.
    mem_bytes: usize,
    committed_seq: u64,
    /// Flushed runs, oldest first (a later run shadows an earlier one).
    ssts: Vec<Arc<sst::Sst>>,
    /// Next SST file number.
    next_sst: u64,
}

/// Take the directory's exclusive advisory lock, or say who already has it.
///
/// `sst::list` only matches `sst-<n>`, so the lock file is inert to the rest of
/// the directory.
///
/// A filesystem that cannot lock at all (some network mounts) is warned about
/// and allowed through. Refusing there would make the database unusable on
/// those mounts, and an unenforceable guarantee is not worth a working
/// installation. A lock that is *held* is always refused.
fn lock_directory(dir: &Path) -> Result<DirLock> {
    let path = dir.join("LOCK");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    // Fully qualified, and via `fs4` rather than std: `File::try_lock` is
    // inherent from Rust 1.89 and would shadow the trait, but this crate
    // promises 1.85. Drop the dependency and call std's directly whenever the
    // MSRV moves past 1.89.
    match fs4::FileExt::try_lock(&file) {
        Ok(()) => Ok(DirLock(file)),
        Err(fs4::TryLockError::WouldBlock) => Err(Error::Conflict(format!(
            concat!(
                "the database at {} is already open by another process. ",
                "One process at a time may open it directly; ",
                "run `drsg serve` and share that instance instead."
            ),
            dir.display()
        ))),
        Err(fs4::TryLockError::Error(e)) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "cannot take the database lock on this filesystem; \
                 a concurrent open will not be detected"
            );
            Ok(DirLock(file))
        }
    }
}

/// The held `<dir>/LOCK`, released explicitly when dropped.
///
/// Closing is not enough: a child forked by any thread of this process holds
/// a copy of the descriptor until it execs, and the lock lives as long as any
/// copy does, so a reopen racing that spawn was refused as "already open by
/// another process". An explicit unlock frees it through every copy.
struct DirLock(File);

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = fs4::FileExt::unlock(&self.0);
    }
}

/// The native LSM engine. `Send + Sync`: reads take a shared lock on `store`,
/// the single writer is serialized by `write_gate`, and the WAL has its own
/// lock so an in-flight `fsync` doesn't block readers.
pub struct NativeEngine {
    store: RwLock<Store>,
    wal: Mutex<File>,
    /// Set when a failed append could not be cut back out of the WAL: its
    /// contents past the last good commit are unknown, so every later write is
    /// refused until a reopen's replay settles them.
    wal_broken: AtomicBool,
    write_gate: WriteGate,
    /// How long `begin_write` waits for the gate, in milliseconds; `0` means
    /// wait forever (the default). Atomic so a server can set it through the
    /// shared `Arc<Database>` after open, without an options struct threaded
    /// through every constructor.
    write_timeout_ms: AtomicU64,
    /// Exclusive advisory lock on `<dir>/LOCK`, held for the engine's lifetime
    /// and released when this handle drops.
    ///
    /// `write_gate` serializes the writer *within* one process; this is what
    /// stops a second process opening the same directory. Without it each
    /// process gets its own WAL offset and its own `next_sst` counter and they
    /// quietly overwrite each other — measured before this existed: two
    /// concurrent imports of 200 nodes each left a database holding 200, with
    /// `check` reporting it healthy. Silent loss that survives the integrity
    /// scan is the worst kind, so the second open is refused instead.
    _lock: DirLock,
    dir: PathBuf,
    flush_threshold: usize,
    /// Live read snapshots (snapshot → reader count), so compaction never
    /// reclaims a version some open reader could still need. Registered under
    /// the store read lock at `begin_read` (see the ordering note there).
    readers: Mutex<BTreeMap<u64, usize>>,
    /// Shared SST block cache + the monotonic id counter that keys it.
    blocks: Arc<BlockCache>,
    next_sst_id: AtomicU64,
    /// History-retention window for time-travel (ROADMAP §4): how many commits
    /// back stay queryable. `0` ⇒ unbounded (never GC across versions — any
    /// past snapshot is reachable, disk grows with history). `n > 0` ⇒ keep
    /// versions down to `committed_seq - n`; older snapshots are compacted away.
    /// Compaction floors its GC at `min(oldest live reader, this)`.
    retain_commits: AtomicU64,
    /// The oldest commit a compaction has kept whole history for: below it,
    /// versions may already be gone, whatever retention says now. Persisted in
    /// [`GC_FLOOR_FILE`] before a compaction removes anything, so a reopen or a
    /// widened retention cannot readmit a snapshot whose versions are gone.
    reclaimed: AtomicU64,
    /// Set once at open by a `serve --follow` replica (arch/01 §9): rejects
    /// `begin_write` outright for the engine's whole lifetime — a replica
    /// never gets promoted, so this needs no runtime setter.
    /// [`Self::apply_replicated`] bypasses it — it's the one write path a
    /// replica is meant to use.
    read_only: bool,
    /// Registered by the web layer once a follower may be subscribed;
    /// invoked synchronously right after each commit's WAL fsync, same
    /// contract as `api::ChangeObserver` ("cheap and non-blocking — the web
    /// layer just forwards into a broadcast channel").
    wal_observer: Mutex<Option<WalObserver>>,
    /// The error from the most recent post-commit maintenance pass
    /// (flush/compaction) that failed, cleared once a later pass succeeds.
    /// Maintenance runs after the batch is durable and published, so its
    /// failure cannot be reported through `commit` without lying about a
    /// write that did land; it is logged and kept here, readable through
    /// `last_maintenance_error` and `Database::last_maintenance_error`.
    last_maintenance_error: Mutex<Option<String>>,
    /// Test seam: parks a flush after its SST is written but before the swap,
    /// so a test can prove readers get through that window.
    #[cfg(test)]
    flush_pause: test_hooks::Pause,
    /// Test seam: makes the next flush's SST write fail, standing in for a
    /// disk that still takes the log but refuses a new file.
    #[cfg(test)]
    sst_write_fault: test_hooks::Fault,
    /// Test seam: makes the next WAL truncation's fsync fail, after the
    /// truncate itself took effect.
    #[cfg(test)]
    wal_sync_fault: test_hooks::Fault,
    /// Test seam: fails one of compaction's unlinks of the runs it merged,
    /// standing in for a crash part-way through removing them.
    #[cfg(test)]
    unlink_fault: test_hooks::FaultAt,
    /// Test seam: the next WAL append writes half its record and fails.
    #[cfg(test)]
    wal_torn_fault: test_hooks::Fault,
    /// Test seam: the next WAL append's fsync fails after the record is written.
    #[cfg(test)]
    wal_fsync_fault: test_hooks::Fault,
    /// Test seam: the next rollback of a failed WAL append fails.
    #[cfg(test)]
    wal_rollback_fault: test_hooks::Fault,
}

impl NativeEngine {
    /// Open an SST, giving it a fresh cache id + a handle to the shared block
    /// cache.
    fn open_sst(&self, path: &Path) -> Result<Arc<sst::Sst>> {
        let id = self.next_sst_id.fetch_add(1, Ordering::Relaxed);
        Ok(Arc::new(sst::Sst::open(path, id, self.blocks.clone())?))
    }
}

impl NativeEngine {
    /// Open (creating if absent) the engine directory at `path`: load its SSTs,
    /// then replay the WAL tail into the memtable.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, WalRecovery::default())
    }

    /// [`Self::open`], choosing what a damaged WAL does to the open.
    pub fn open_with(path: impl AsRef<Path>, recovery: WalRecovery) -> Result<Self> {
        Self::open_with_options(path, DEFAULT_FLUSH_THRESHOLD, false, recovery)
    }

    /// Open in read-only mode (`serve --follow`, arch/01 §9): `begin_write`
    /// refuses for this handle's whole lifetime. [`Self::apply_replicated`]
    /// is unaffected — it's how a replica applies what it follows.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_read_only_with(path, WalRecovery::default())
    }

    /// [`Self::open_read_only`], choosing what a damaged WAL does to the open.
    pub fn open_read_only_with(path: impl AsRef<Path>, recovery: WalRecovery) -> Result<Self> {
        Self::open_with_options(path, DEFAULT_FLUSH_THRESHOLD, true, recovery)
    }

    /// Test-only: the conformance suite wants a tiny flush threshold to
    /// exercise SST rotation without writing megabytes of fixtures.
    #[cfg(test)]
    pub(crate) fn open_with_threshold(
        path: impl AsRef<Path>,
        flush_threshold: usize,
    ) -> Result<Self> {
        Self::open_with_options(path, flush_threshold, false, WalRecovery::default())
    }

    fn open_with_options(
        path: impl AsRef<Path>,
        flush_threshold: usize,
        read_only: bool,
        recovery: WalRecovery,
    ) -> Result<Self> {
        let dir = path.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;
        // Before anything else touches the directory.
        let lock = lock_directory(&dir)?;

        let mut store = Store {
            next_sst: sst::next_number(&dir),
            ..Store::default()
        };
        let reclaimed = read_gc_floor(&dir)?;
        let blocks = new_block_cache();
        let mut next_id = 0u64;
        // SSTs first (oldest→newest), tracking the highest sequence they hold.
        for sst_path in sst::list(&dir) {
            let s = sst::Sst::open(&sst_path, next_id, blocks.clone())?;
            next_id += 1;
            store.committed_seq = store.committed_seq.max(s.max_seq);
            store.ssts.push(Arc::new(s));
        }
        // A read takes the first run holding a version, so the runs are ordered
        // by the newest sequence each holds, not by file number: an upgraded
        // run's rewrite is numbered above runs newer than its contents. The sort
        // is stable, so a tie keeps file order.
        store.ssts.sort_by_key(|s| s.max_seq);

        // Then the WAL tail (records not yet folded into an SST).
        let wal_path = dir.join("wal");
        let fresh = !wal_path.exists();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&wal_path)?;
        // A brand-new store's directory entries (LOCK, wal) are made durable
        // now: each commit fsyncs the WAL file itself, but on a filesystem that
        // does not journal the parent on a file fsync the entry could still be
        // lost in a crash before the first flush, which is the first time the
        // directory is otherwise fsynced — every commit until then with it.
        if fresh {
            sync_dir(&dir)?;
        }
        let replayed = replay(&mut file, &mut store)?;
        if replayed.stranded > 0 && recovery == WalRecovery::RefuseIntact {
            return Err(Error::Corrupt(format!(
                "the WAL at {} is damaged at byte {}, and {} intact commit(s) follow \
                 the damage; nothing was truncated. An open that truncates keeps \
                 what precedes the damage and discards them",
                wal_path.display(),
                replayed.valid,
                replayed.stranded
            )));
        }
        if replayed.stranded > 0 {
            tracing::warn!(
                path = %wal_path.display(),
                offset = replayed.valid,
                discarded = replayed.stranded,
                "the WAL is damaged before its end, not torn by a crash: \
                 the intact commits after the damage are discarded"
            );
        }
        file.set_len(replayed.valid)?;
        file.seek(SeekFrom::Start(replayed.valid))?;

        Ok(Self {
            store: RwLock::new(store),
            wal: Mutex::new(file),
            wal_broken: AtomicBool::new(false),
            write_gate: WriteGate::new(),
            write_timeout_ms: AtomicU64::new(0),
            _lock: lock,
            dir,
            flush_threshold,
            readers: Mutex::new(BTreeMap::new()),
            blocks,
            next_sst_id: AtomicU64::new(next_id),
            // Unbounded history by default (keep every version): time-travel to
            // any past commit "just works". A host caps it via `set_retention`.
            retain_commits: AtomicU64::new(0),
            reclaimed: AtomicU64::new(reclaimed),
            read_only,
            wal_observer: Mutex::new(None),
            last_maintenance_error: Mutex::new(None),
            #[cfg(test)]
            flush_pause: test_hooks::Pause::default(),
            #[cfg(test)]
            sst_write_fault: test_hooks::Fault::default(),
            #[cfg(test)]
            wal_sync_fault: test_hooks::Fault::default(),
            #[cfg(test)]
            unlink_fault: test_hooks::FaultAt::default(),
            #[cfg(test)]
            wal_torn_fault: test_hooks::Fault::default(),
            #[cfg(test)]
            wal_fsync_fault: test_hooks::Fault::default(),
            #[cfg(test)]
            wal_rollback_fault: test_hooks::Fault::default(),
        })
    }

    /// The error from the latest failed flush/compaction, if the most recent
    /// maintenance pass failed. A commit whose batch is durable returns `Ok`
    /// even when the maintenance it triggered fails (the write is safe; the
    /// memtable/WAL just stay larger than intended until the next commit
    /// retries), so this is where that failure is surfaced.
    pub fn last_maintenance_error(&self) -> Option<String> {
        self.last_maintenance_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Test seam for the `api` layer: fail the next SST write, so a test
    /// above this module can produce a remembered maintenance failure
    /// without reaching into the engine's private hooks.
    #[cfg(test)]
    pub(crate) fn arm_sst_write_fault(&self) {
        self.sst_write_fault.arm();
    }

    /// Flush the memtable to a new SST and rotate the WAL, if the memtable is
    /// over threshold. Called from `commit` after the batch is published and
    /// the store write lock released, still under the write gate.
    ///
    /// The SST is written under the store *read* lock, so readers keep going
    /// through the write+fsync. That is sound because the memtable only ever
    /// changes inside `durable_commit`, and the gate makes this the only
    /// `durable_commit` in flight: between publish and the swap below the
    /// memtable is effectively immutable, and the SST is an exact copy of it
    /// stamped with the same sequences. The swap itself — run in, memtable
    /// out — is the only step that takes the write lock, and it is a few
    /// pointer moves; a reader before or after it sees the same versions. The
    /// SST is made durable before the WAL is truncated.
    fn maybe_flush(&self) -> Result<()> {
        let (path, n) = {
            let store = self.store.read().unwrap_or_else(|e| e.into_inner());
            if store.mem_bytes < self.flush_threshold || store.mem.is_empty() {
                return Ok(());
            }
            let n = store.next_sst;
            let path = self.dir.join(format!("sst-{n:06}"));
            #[cfg(test)]
            self.sst_write_fault.trip()?;
            sst::write(&path, &store.mem, store.committed_seq)?;
            #[cfg(test)]
            self.flush_pause.wait();
            (path, n)
        };
        let s = self.open_sst(&path)?;
        {
            let mut store = self.store.write().unwrap_or_else(|e| e.into_inner());
            // A failed attempt (write error above, or open_sst) leaves the
            // number unclaimed and the memtable in place; the retry the next
            // commit makes overwrites the same name via rename.
            store.next_sst = n + 1;
            store.ssts.push(s);
            store.mem.clear();
            store.mem_bytes = 0;
        }

        // The flushed records are now durable in the SST → drop them from the
        // WAL. Losing the truncation itself would be harmless (the next open
        // would replay records already captured by the SST, which is
        // idempotent), but the truncate is a metadata change and the SST
        // rename before it another, so the directory is fsynced to make the
        // new file list durable in the same order the code produced it.
        let mut f = self.wal.lock().unwrap_or_else(|e| e.into_inner());
        f.set_len(0)?;
        // The cursor moves the instant the file is cut, before anything that
        // can fail: a commit is Ok even when its maintenance fails, so were the
        // fsync below to fail with the cursor still at the old end, every later
        // batch would be appended behind a zero-filled hole that replay reads
        // as an empty torn tail — durable commits, lost on the next open.
        f.seek(SeekFrom::Start(0))?;
        f.sync_all()?;
        #[cfg(test)]
        self.wal_sync_fault.trip()?;
        sync_dir(&self.dir)?;
        Ok(())
    }

    /// Set the time-travel retention window: keep the last `keep_commits`
    /// commits queryable (`None` ⇒ unbounded, the default). Takes effect on the
    /// next compaction; it never resurrects versions an earlier compaction has
    /// already reclaimed.
    pub fn set_retention(&self, keep_commits: Option<u64>) {
        self.retain_commits
            .store(keep_commits.unwrap_or(0), Ordering::Relaxed);
    }

    /// The latest committed sequence — the newest snapshot a reader can pin.
    pub fn committed_seq(&self) -> u64 {
        self.store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .committed_seq
    }

    /// The oldest sequence retention keeps queryable at `committed_seq`: the
    /// floor below which time-travel is refused. `0` under unbounded retention.
    fn retention_floor(&self, committed_seq: u64) -> u64 {
        match self.retain_commits.load(Ordering::Relaxed) {
            0 => 0, // unbounded — keep everything reachable
            keep => committed_seq.saturating_sub(keep),
        }
    }

    /// Refuse every snapshot below `floor` from now on, durably: the versions
    /// a read there would need are gone, or were never this store's.
    pub(crate) fn raise_reclaimed(&self, floor: u64) -> Result<()> {
        if floor > self.reclaimed.load(Ordering::SeqCst) {
            write_gc_floor(&self.dir, floor)?;
            self.reclaimed.store(floor, Ordering::SeqCst);
        }
        Ok(())
    }

    /// The oldest snapshot a reader may pin at `committed_seq`: the retention
    /// floor, raised to what a compaction has already reclaimed.
    fn readable_floor(&self, committed_seq: u64) -> u64 {
        self.retention_floor(committed_seq)
            .max(self.reclaimed.load(Ordering::SeqCst))
    }

    /// The oldest sequence still retained (a reader may pin any snapshot in
    /// `[retained_floor, committed_seq]`).
    pub fn retained_floor(&self) -> u64 {
        self.readable_floor(self.committed_seq())
    }

    /// A read transaction pinned to a past commit sequence (time-travel / AS
    /// OF, ROADMAP §4). Like [`begin_read`](StorageEngine::begin_read) it
    /// registers the snapshot under the store read lock, so a concurrent
    /// compaction honours it and won't reclaim versions it needs. Errors if
    /// `snapshot` is in the future (beyond the latest commit) or older than the
    /// retained history.
    pub fn begin_read_at(&self, snapshot: u64) -> Result<NativeReadTxn<'_>> {
        let store = self.store.read().unwrap_or_else(|e| e.into_inner());
        let committed = store.committed_seq;
        if snapshot > committed {
            return Err(Error::InvalidArgument(format!(
                "cannot read as of {snapshot}: the latest commit is {committed}"
            )));
        }
        let floor = self.readable_floor(committed);
        if snapshot < floor {
            return Err(Error::InvalidArgument(format!(
                "cannot read as of {snapshot}: older than the retained history \
                 (oldest retained commit is {floor})"
            )));
        }
        *self
            .readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(snapshot)
            .or_insert(0) += 1;
        drop(store);
        Ok(NativeReadTxn {
            engine: self,
            snapshot,
        })
    }

    /// The oldest sequence any live reader can still observe — the floor below
    /// which older versions are unreachable and may be reclaimed. With no
    /// readers, that's the committed sequence (everything below the newest
    /// version per key is dead), unless retention pins history further back.
    fn min_snapshot(&self, committed_seq: u64) -> u64 {
        let reader_floor = {
            let readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
            readers
                .keys()
                .next()
                .copied()
                .unwrap_or(committed_seq)
                .min(committed_seq)
        };
        // Retention lowers the floor so bounded history (or an unbounded 0) keeps
        // more than live readers alone would.
        reader_floor.min(self.retention_floor(committed_seq))
    }

    /// If enough runs have accumulated, merge them all into one, dropping
    /// versions no reader can reach. Called from `commit` (single writer) after
    /// the store lock is released, so the heavy merge I/O doesn't block readers.
    /// How many runs still carry the v1 format, whose blocks have no checksum.
    ///
    /// A compaction rewrites what it merges, so a busy store upgrades itself —
    /// but `maybe_compact` only fires above `COMPACTION_TRIGGER` runs, and a
    /// store that settles below it never would. This is what makes the gap
    /// visible, and [`Self::upgrade_runs`] is what closes it.
    pub(crate) fn legacy_runs(&self) -> usize {
        let store = self.store.read().unwrap_or_else(|e| e.into_inner());
        store.ssts.iter().filter(|s| s.is_legacy()).count()
    }

    /// Rewrite every v1 run as v2, so its blocks gain the checksum that turns
    /// a bit-rotted read into an error instead of a wrong answer.
    ///
    /// One run at a time, and a rewrite rather than a merge: the entries are
    /// re-encoded exactly as they stand, so nothing is GC'd and no version
    /// becomes unreachable — a store upgraded this way holds what it held. The
    /// writer slot is taken for the whole pass, because a flush or compaction
    /// running in between would be swapping the same `ssts` vector.
    ///
    /// Returns how many runs were rewritten. Safe to call on a store that has
    /// none, and safe to interrupt: each run is swapped in and its predecessor
    /// unlinked before the next is read, so a crash leaves a prefix upgraded
    /// and the rest to do next time.
    pub(crate) fn upgrade_runs(&self) -> Result<usize> {
        let _slot = self.write_gate.acquire(None)?;
        let mut done = 0usize;
        loop {
            // Re-read each time: the run just swapped in changed the vector.
            let legacy = {
                let store = self.store.read().unwrap_or_else(|e| e.into_inner());
                store.ssts.iter().find(|s| s.is_legacy()).map(Arc::clone)
            };
            let Some(old) = legacy else { break };
            let next = {
                let store = self.store.read().unwrap_or_else(|e| e.into_inner());
                store.next_sst
            };
            let path = self.dir.join(format!("sst-{next:06}"));
            let count_hint = usize::try_from(old.count).unwrap_or(usize::MAX);
            sst::write_sorted(&path, old.entries(), count_hint, old.max_seq)?;
            let fresh = self.open_sst(&path)?;

            // Swap this run for its rewrite, leaving every other run alone.
            let replaced = {
                let mut store = self.store.write().unwrap_or_else(|e| e.into_inner());
                store.next_sst = next + 1;
                match store.ssts.iter().position(|s| Arc::ptr_eq(s, &old)) {
                    Some(i) => Some(std::mem::replace(&mut store.ssts[i], fresh)),
                    // A compaction cannot have run — we hold the slot — but if
                    // the run is gone, the new file is not this store's.
                    None => None,
                }
            };
            let Some(replaced) = replaced else {
                std::fs::remove_file(&path)?;
                sync_dir(&self.dir)?;
                break;
            };
            let old_path = replaced.path.clone();
            drop(replaced);
            drop(old);
            std::fs::remove_file(&old_path).or_else(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            })?;
            sync_dir(&self.dir)?;
            done += 1;
        }
        Ok(done)
    }

    fn maybe_compact(&self) -> Result<()> {
        // Snapshot the runs to merge under a brief read lock.
        let (runs, committed_seq, next) = {
            let store = self.store.read().unwrap_or_else(|e| e.into_inner());
            if store.ssts.len() <= COMPACTION_TRIGGER {
                return Ok(());
            }
            (store.ssts.clone(), store.committed_seq, store.next_sst)
        };
        let min_snap = self.min_snapshot(committed_seq);

        // Stream the runs through a k-way merge (a later run's version wins)
        // and the version GC straight into the new file: memory is one block
        // per run plus one key's version group, not the sum of the runs. The
        // merged run is stamped with the newest sequence any input held, which
        // stays right when GC drops the newest entry of an all-dead key.
        let max_seq = runs
            .iter()
            .map(|r| r.max_seq)
            .max()
            .unwrap_or(committed_seq);
        let count_hint = runs.iter().map(|r| r.count).sum::<u64>();
        let count_hint = usize::try_from(count_hint).unwrap_or(usize::MAX);
        let path = self.dir.join(format!("sst-{next:06}"));
        {
            let merged = MergeIter::new(runs.iter().map(|r| r.entries()));
            let kept = gc_versions(merged, min_snap);
            sst::write_sorted(&path, kept, count_hint, max_seq)?;
        }
        let merged_sst = self.open_sst(&path)?;

        // The merged run may lack versions below `min_snap`: record that before
        // it replaces anything, so no reader is admitted below it, now or after
        // a reopen.
        self.raise_reclaimed(min_snap)?;

        // Swap the merged runs out for the single new run. Single writer ⇒ the
        // first `runs.len()` entries are exactly the ones we merged.
        let old = {
            let mut store = self.store.write().unwrap_or_else(|e| e.into_inner());
            let tail = store.ssts.split_off(runs.len());
            let mut fresh = Vec::with_capacity(1 + tail.len());
            fresh.push(merged_sst);
            fresh.extend(tail);
            let old = std::mem::replace(&mut store.ssts, fresh);
            store.next_sst = next + 1;
            old
        };

        // Delete the merged runs' files. Their `Arc`s drop here (readers never
        // retain a run across a call), closing the handles first. Oldest run
        // first, then the directory is fsynced: the merged run may have GC'd a
        // key whose put sits in an old run and whose tombstone in a newer one,
        // so were the newer unlink to reach disk without the older, a crash
        // would bring the put back with nothing shadowing it. A journal that
        // persists unlinks in order can then never leave that shape, and the
        // fsync makes the whole removal durable rather than a crash's choice.
        let paths: Vec<PathBuf> = old.iter().map(|s| s.path.clone()).collect();
        drop(old);
        for p in paths {
            #[cfg(test)]
            self.unlink_fault.trip()?;
            std::fs::remove_file(&p).or_else(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            })?;
        }
        sync_dir(&self.dir)?;
        Ok(())
    }
}

/// The file holding [`NativeEngine::reclaimed`]: eight bytes, little-endian.
const GC_FLOOR_FILE: &str = "gc-floor";

/// The reclaimed floor a compaction persisted in `dir`, or `0` when none has.
fn read_gc_floor(dir: &Path) -> Result<u64> {
    match std::fs::read(dir.join(GC_FLOOR_FILE)) {
        Ok(bytes) => <[u8; 8]>::try_from(bytes.as_slice())
            .map(u64::from_le_bytes)
            .map_err(|_| {
                Error::Corrupt(format!(
                    "{GC_FLOOR_FILE} holds {} bytes, not 8",
                    bytes.len()
                ))
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

/// Persist `floor` as the reclaimed floor: written aside, fsynced, renamed
/// over the old one and the directory fsynced, so a crash leaves either value.
fn write_gc_floor(dir: &Path, floor: u64) -> Result<()> {
    let tmp = dir.join(format!("{GC_FLOOR_FILE}.tmp"));
    let mut f = File::create(&tmp)?;
    f.write_all(&floor.to_le_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, dir.join(GC_FLOOR_FILE))?;
    sync_dir(dir)
}

/// Make a directory's entry list durable: on unix a rename or truncate is
/// only guaranteed to survive a crash once the *directory* is fsynced too,
/// otherwise a just-renamed SST can vanish while the WAL that held its records
/// has already been cut. Windows has no directory fsync (NTFS journals
/// metadata), so this is a no-op there.
pub(super) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// The k-way merge of several runs' entry sweeps into one `(table, key, seq
/// DESC)` stream — compaction's input. Each sweep keeps one block resident and
/// the heap holds one entry per run, so the merge's memory is proportional to
/// the number of runs, not to their size. Runs are given oldest first; should
/// two runs ever carry the same `(table, key, seq)`, the later run's entry is
/// the one emitted (what the memtable-based merge used to produce by
/// overwriting) and the earlier one is dropped.
struct MergeIter<I: Iterator<Item = Result<(MemKey, Op)>>> {
    runs: Vec<I>,
    heap: BinaryHeap<Reverse<MergeHead>>,
    last: Option<MemKey>,
    /// A sweep's error is delivered once and ends the merge.
    done: bool,
}

/// A run's current front entry. Ordered by key, then by *later run first*, so
/// equal keys pop in the order that lets the newest run win.
struct MergeHead {
    key: MemKey,
    run: usize,
    op: Op,
}

impl PartialEq for MergeHead {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for MergeHead {}
impl PartialOrd for MergeHead {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for MergeHead {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key
            .cmp(&other.key)
            .then_with(|| other.run.cmp(&self.run))
    }
}

impl<I: Iterator<Item = Result<(MemKey, Op)>>> MergeIter<I> {
    /// `runs` oldest first. Priming reads one block per run; a read error
    /// there is reported by the first `next`.
    fn new(runs: impl IntoIterator<Item = I>) -> Self {
        Self {
            runs: runs.into_iter().collect(),
            heap: BinaryHeap::new(),
            last: None,
            done: false,
        }
    }

    /// Pull `run`'s next entry onto the heap (nothing if the run is drained).
    fn advance(&mut self, run: usize) -> Result<()> {
        if let Some(next) = self.runs[run].next() {
            let (key, op) = next?;
            self.heap.push(Reverse(MergeHead { key, run, op }));
        }
        Ok(())
    }

    fn fail(&mut self, e: Error) -> Option<Result<(MemKey, Op)>> {
        self.done = true;
        self.heap.clear();
        Some(Err(e))
    }
}

impl<I: Iterator<Item = Result<(MemKey, Op)>>> Iterator for MergeIter<I> {
    type Item = Result<(MemKey, Op)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        if self.last.is_none() && self.heap.is_empty() {
            // First call: prime every run.
            for run in 0..self.runs.len() {
                if let Err(e) = self.advance(run) {
                    return self.fail(e);
                }
            }
        }
        loop {
            let Reverse(MergeHead { key, run, op }) = self.heap.pop()?;
            if let Err(e) = self.advance(run) {
                return self.fail(e);
            }
            if self.last.as_ref() == Some(&key) {
                continue; // an older run's copy of an entry already emitted
            }
            self.last = Some(key.clone());
            return Some(Ok((key, op)));
        }
    }
}

/// Reclaim dead versions from a merged stream, itself streaming: `merged` is
/// in `(table, key, seq DESC)` order, so a key's versions arrive together
/// newest-first. Keep versions down to and including the first at or below
/// `min_snapshot` (the "floor" a reader at that snapshot would see); drop
/// everything older. A key whose only survivor is a tombstone at/below the
/// floor is dropped entirely — this is the bottom run, so nothing older can
/// resurface. Memory is one key's version group; an input error is passed
/// through and ends the stream.
fn gc_versions<I: Iterator<Item = Result<(MemKey, Op)>>>(
    merged: I,
    min_snapshot: u64,
) -> GcIter<I> {
    GcIter {
        merged,
        min_snapshot,
        cur: None,
        group: Vec::new(),
        out: VecDeque::new(),
        done: false,
    }
}

/// See [`gc_versions`].
struct GcIter<I> {
    merged: I,
    min_snapshot: u64,
    /// The key whose versions `group` is collecting.
    cur: Option<(u8, Vec<u8>)>,
    group: Vec<(u64, Op)>,
    /// Survivors of the last closed group, drained before more input is read.
    out: VecDeque<(MemKey, Op)>,
    done: bool,
}

impl<I: Iterator<Item = Result<(MemKey, Op)>>> Iterator for GcIter<I> {
    type Item = Result<(MemKey, Op)>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = self.out.pop_front() {
                return Some(Ok(item));
            }
            if self.done {
                return None;
            }
            match self.merged.next() {
                Some(Err(e)) => {
                    self.done = true;
                    return Some(Err(e));
                }
                Some(Ok(((table, key, Reverse(seq)), op))) => {
                    let same = matches!(&self.cur, Some((t, k)) if *t == table && *k == key);
                    if !same {
                        if let Some((t, k)) = self.cur.take() {
                            emit_group(t, k, &mut self.group, self.min_snapshot, &mut self.out);
                        }
                        self.cur = Some((table, key));
                    }
                    self.group.push((seq, op)); // newest-first per key
                }
                None => {
                    self.done = true;
                    if let Some((t, k)) = self.cur.take() {
                        emit_group(t, k, &mut self.group, self.min_snapshot, &mut self.out);
                    }
                }
            }
        }
    }
}

/// Emit the surviving versions of one key (its `group`, newest-first), then
/// leave `group` empty for the next key. The key is owned so the last surviving
/// version takes it without a copy; only a key with several survivors clones
/// it, and keys are small next to values.
fn emit_group(
    table: u8,
    key: Vec<u8>,
    group: &mut Vec<(u64, Op)>,
    min_snapshot: u64,
    out: &mut VecDeque<(MemKey, Op)>,
) {
    let mut keep = 0;
    for (seq, _) in group.iter() {
        keep += 1;
        if *seq <= min_snapshot {
            break; // floor reached; older versions are unreachable
        }
    }
    group.truncate(keep);
    // A lone tombstone at/below the floor leaves nothing to shadow → drop it.
    if let [(seq, Op::Del)] = group.as_slice()
        && *seq <= min_snapshot
    {
        group.clear();
        return;
    }
    let last = group.len().saturating_sub(1);
    let mut key = Some(key);
    for (i, (seq, op)) in group.drain(..).enumerate() {
        let k = if i == last {
            key.take()
                .expect("the key is handed out once, to the last survivor")
        } else {
            key.as_ref()
                .expect("still held until the last survivor")
                .clone()
        };
        out.push_back(((table, k, Reverse(seq)), op));
    }
}

#[cfg(test)]
mod test_hooks;

#[cfg(test)]
mod gc_tests;

#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod lean_tests;

impl StorageEngine for NativeEngine {
    type ReadTxn<'a> = NativeReadTxn<'a>;
    type WriteTxn<'a> = NativeWriteTxn<'a>;

    fn begin_read(&self) -> Result<NativeReadTxn<'_>> {
        // Read the snapshot AND register it while holding the store read lock.
        // A commit sets `committed_seq` under the store *write* lock, so any
        // reader whose snapshot is below a commit's sequence necessarily
        // registered before that commit — hence before the compaction that
        // commit may run. Compaction can therefore trust the reader set to bound
        // what it reclaims. (A reader that registers later sees the new
        // `committed_seq` and only needs the newest versions, which survive.)
        let store = self.store.read().unwrap_or_else(|e| e.into_inner());
        let snapshot = store.committed_seq;
        *self
            .readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(snapshot)
            .or_insert(0) += 1;
        drop(store);
        Ok(NativeReadTxn {
            engine: self,
            snapshot,
        })
    }

    fn begin_write(&self) -> Result<NativeWriteTxn<'_>> {
        if self.read_only {
            return Err(Error::ReadOnly(
                "this database is a read-only replica (serve --follow)".into(),
            ));
        }
        self.begin_write_unchecked()
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) {
        // Saturating: a timeout longer than ~584 million years is the caller
        // meaning "forever", and `0` already encodes that. Sub-millisecond
        // values round up to 1ms rather than to 0, so a small timeout never
        // silently becomes an unbounded wait.
        let ms = match timeout {
            None => 0,
            Some(d) => u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1),
        };
        self.write_timeout_ms.store(ms, Ordering::Relaxed);
    }
}

// ---- merged reads over memtable + SSTs -------------------------------------

/// Newest memtable version of `(table, key)` visible at `snapshot`.
fn mem_op(mem: &BTreeMap<MemKey, Op>, table: u8, key: &[u8], snapshot: u64) -> Option<Op> {
    let lo = (table, key.to_vec(), Reverse(u64::MAX));
    let hi = (table, key.to_vec(), Reverse(0u64));
    for ((_, _, Reverse(seq)), op) in mem.range(lo..=hi) {
        if *seq <= snapshot {
            return Some(op.clone());
        }
    }
    None
}

/// Newest-visible `Op` per memtable user key in `[start, end)`, written into
/// `out` (shadowing whatever the SSTs contributed).
fn mem_range_ops(
    mem: &BTreeMap<MemKey, Op>,
    table: u8,
    start: &[u8],
    end: Option<&[u8]>,
    snapshot: u64,
    out: &mut BTreeMap<Vec<u8>, Op>,
) {
    let lo = Bound::Included((table, start.to_vec(), Reverse(u64::MAX)));
    let hi = match end {
        Some(e) => Bound::Excluded((table, e.to_vec(), Reverse(u64::MAX))),
        None => Bound::Excluded((table + 1, Vec::new(), Reverse(u64::MAX))),
    };
    let mut cur: Option<Vec<u8>> = None;
    for ((_, user, Reverse(seq)), op) in mem.range((lo, hi)) {
        if cur.as_deref() == Some(user.as_slice()) {
            continue;
        }
        if *seq > snapshot {
            continue;
        }
        cur = Some(user.clone());
        out.insert(user.clone(), op.clone());
    }
}

/// Value of `(table, key)` visible at `snapshot`, merging memtable over SSTs
/// (newest run first). The first source with a version wins — a tombstone there
/// means "deleted", shadowing older runs.
fn committed_get(store: &Store, table: u8, key: &[u8], snapshot: u64) -> Result<Option<Vec<u8>>> {
    if let Some(op) = mem_op(&store.mem, table, key, snapshot) {
        return Ok(op.into_value());
    }
    for s in store.ssts.iter().rev() {
        if let Some(op) = s.get(table, key, snapshot)? {
            return Ok(op.into_value());
        }
    }
    Ok(None)
}

/// Visible `(key, value)` pairs of `table` in `[start, end)` at `snapshot`,
/// merged across all runs. Applying oldest→newest with the memtable last means
/// a newer run's `Put`/`Del` overrides an older one; surviving tombstones are
/// then dropped.
fn committed_values(
    store: &Store,
    table: u8,
    start: &[u8],
    end: Option<&[u8]>,
    snapshot: u64,
) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let mut ops: BTreeMap<Vec<u8>, Op> = BTreeMap::new();
    for s in store.ssts.iter() {
        s.range(table, start, end, snapshot, &mut ops)?;
    }
    mem_range_ops(&store.mem, table, start, end, snapshot, &mut ops);
    Ok(ops
        .into_iter()
        .filter_map(|(k, op)| op.into_value().map(|v| (k, v)))
        .collect())
}

pub struct NativeReadTxn<'a> {
    engine: &'a NativeEngine,
    snapshot: u64,
}

impl Drop for NativeReadTxn<'_> {
    fn drop(&mut self) {
        let mut readers = self
            .engine
            .readers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let std::collections::btree_map::Entry::Occupied(mut e) = readers.entry(self.snapshot) {
            *e.get_mut() -= 1;
            if *e.get() == 0 {
                e.remove();
            }
        }
    }
}

impl ReadTransaction for NativeReadTxn<'_> {
    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let store = self.engine.store.read().unwrap_or_else(|e| e.into_inner());
        committed_get(&store, table as u8, key, self.snapshot)
    }

    fn range(
        &self,
        table: TableId,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<Box<dyn Iterator<Item = Result<KvPair>> + '_>> {
        let store = self.engine.store.read().unwrap_or_else(|e| e.into_inner());
        let out = committed_values(&store, table as u8, start, end, self.snapshot)?;
        Ok(Box::new(out.into_iter().map(Ok)))
    }
}

pub struct NativeWriteTxn<'a> {
    engine: &'a NativeEngine,
    _gate: WriteGuard<'a>,
    snapshot: u64,
    /// Staged mutations, last-write-wins per key (seq assigned at commit).
    buf: BTreeMap<(u8, Vec<u8>), Op>,
}

impl ReadTransaction for NativeWriteTxn<'_> {
    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(op) = self.buf.get(&(table as u8, key.to_vec())) {
            return Ok(op.clone().into_value());
        }
        let store = self.engine.store.read().unwrap_or_else(|e| e.into_inner());
        committed_get(&store, table as u8, key, self.snapshot)
    }

    fn range(
        &self,
        table: TableId,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<Box<dyn Iterator<Item = Result<KvPair>> + '_>> {
        let mut out = {
            let store = self.engine.store.read().unwrap_or_else(|e| e.into_inner());
            committed_values(&store, table as u8, start, end, self.snapshot)?
        };
        let in_range = |k: &[u8]| k >= start && end.is_none_or(|e| k < e);
        for ((t, user), op) in &self.buf {
            if *t != table as u8 || !in_range(user) {
                continue;
            }
            match op {
                Op::Put(v) => {
                    out.insert(user.clone(), v.clone());
                }
                Op::Del => {
                    out.remove(user);
                }
            }
        }
        Ok(Box::new(out.into_iter().map(Ok)))
    }
}

impl WriteTransaction for NativeWriteTxn<'_> {
    fn put(&mut self, table: TableId, key: &[u8], value: &[u8]) -> Result<()> {
        self.buf
            .insert((table as u8, key.to_vec()), Op::Put(value.to_vec()));
        Ok(())
    }

    /// The buffer holds these bytes until commit and then moves them into the
    /// memtable, so there is no reason to copy what the caller already built.
    fn put_owned(&mut self, table: TableId, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        self.buf.insert((table as u8, key), Op::Put(value));
        Ok(())
    }

    fn delete(&mut self, table: TableId, key: &[u8]) -> Result<()> {
        self.buf.insert((table as u8, key.to_vec()), Op::Del);
        Ok(())
    }

    fn delete_prefix(&mut self, table: TableId, prefix: &[u8]) -> Result<()> {
        let t = table as u8;
        self.buf
            .retain(|(bt, k), _| !(*bt == t && k.starts_with(prefix)));
        let end = prefix_successor(prefix);
        let victims: Vec<Vec<u8>> = {
            let store = self.engine.store.read().unwrap_or_else(|e| e.into_inner());
            committed_values(&store, t, prefix, end.as_deref(), self.snapshot)?
                .into_keys()
                .collect()
        };
        for k in victims {
            self.buf.insert((t, k), Op::Del);
        }
        Ok(())
    }

    fn commit(self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let seq = self.snapshot + 1;
        self.engine.durable_commit(seq, self.buf).map(|_| ())
    }
}

impl NativeWriteTxn<'_> {
    /// Commit at `max(snapshot + 1, floor)`: the freshly allocated sequence
    /// unless the caller needs the store to stand at (at least) `floor`
    /// afterwards. Snapshot restore on a replica is the caller: it lands the
    /// master's data at the master's own sequence, so that the master's next
    /// live batch — stamped one past that — is above this store's
    /// `committed_seq` and [`NativeEngine::apply_replicated`] accepts it
    /// rather than refusing it as a replay. Sequences still only advance:
    /// the floor can only lift the commit, never lower it below the next
    /// free sequence.
    pub(crate) fn commit_at_least(self, floor: u64) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let seq = (self.snapshot + 1).max(floor);
        self.engine.durable_commit(seq, self.buf).map(|_| ())
    }
}

impl NativeEngine {
    /// Append `ops` as one WAL batch at `seq`, fsync, notify a registered
    /// replication observer, then publish to the memtable and flush/compact
    /// as needed. Shared by [`NativeWriteTxn::commit`] (`seq = snapshot + 1`,
    /// a freshly allocated sequence) and [`Self::apply_replicated`] (`seq`
    /// taken verbatim from the source it's replicating, so a replica's
    /// commit sequence matches its master's exactly).
    ///
    /// Returns `Ok(seq)` as soon as the batch is durable *and* published: from
    /// that point the write has happened, and a caller that treated an `Err`
    /// as "nothing landed" (the API layer applies index/keyword events only
    /// after `Ok`) would drift from the KV. So the maintenance that follows
    /// (flush, compaction) never fails the commit; its error is logged and
    /// parked in [`Self::last_maintenance_error`], and the next commit simply
    /// retries — a failed flush leaves the memtable over threshold, a failed
    /// compaction leaves the runs in place.
    fn durable_commit(&self, seq: u64, ops: BTreeMap<(u8, Vec<u8>), Op>) -> Result<u64> {
        let batch = WalBatchRef {
            seq,
            ops: ops
                .iter()
                .map(|((t, k), op)| WalOpRef {
                    table: *t,
                    key: k,
                    value: match op {
                        Op::Put(v) => Some(v.as_slice()),
                        Op::Del => None,
                    },
                })
                .collect(),
        };

        // Durability first: append + fsync the WAL before publishing.
        self.append_durably(&batch)?;

        // Notify a replication subscriber, if any, before publishing — same
        // "durable before visible" ordering as the WAL fsync itself. Skipped
        // entirely (no clone of `ops`) when nobody's registered, so a master
        // with no followers pays nothing for this. The observer is called with
        // its slot's mutex *released*: an observer that blocks (a full channel,
        // a slow subscriber) must not wedge `set_wal_observer`, and one that
        // re-registers from inside the callback must not deadlock. Batches
        // still reach it strictly in commit order because every caller of
        // `durable_commit` holds the write gate for the whole call.
        {
            let observer = self
                .wal_observer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(obs) = observer {
                let replicated = ReplicatedBatch {
                    seq,
                    ops: ops
                        .iter()
                        .map(|((t, k), op)| ReplicatedOp {
                            table: TableId::from_index(*t)
                                .expect("table byte written by this engine is always valid"),
                            key: k.clone(),
                            value: match op {
                                Op::Put(v) => Some(v.clone()),
                                Op::Del => None,
                            },
                        })
                        .collect(),
                };
                obs(replicated);
            }
        }

        // Publish to the memtable and advance the sequence.
        {
            let mut store = self.store.write().unwrap_or_else(|e| e.into_inner());
            for ((t, k), op) in ops {
                store.mem_bytes += 1 + k.len() + 8 + op.value_len();
                store.mem.insert((t, k, Reverse(seq)), op);
            }
            store.committed_seq = seq;
        }
        // Flush and compact outside the store write lock (their I/O shouldn't
        // block reads); both are safe there because the gate is still held.
        let maintained = self.maybe_flush().and_then(|()| self.maybe_compact());
        self.record_maintenance(seq, maintained);
        Ok(seq)
    }

    /// Append `batch` to the WAL and fsync it, or leave the WAL as it was.
    ///
    /// A failed append or fsync is cut back to where the record began: a torn
    /// record left in place would end replay before every later commit, and a
    /// written one whose fsync failed would replay a commit its caller was told
    /// failed. If the cut itself fails, the WAL is marked broken and every
    /// later write refused until a reopen's replay settles what it holds.
    fn append_durably(&self, batch: &WalBatchRef<'_>) -> Result<()> {
        let record = wal_record(batch)?;
        let mut wal = self.wal.lock().unwrap_or_else(|e| e.into_inner());
        if self.wal_broken.load(Ordering::SeqCst) {
            return Err(Error::Corrupt(
                "an earlier failed WAL append could not be rolled back; \
                 reopen the store to recover"
                    .into(),
            ));
        }
        let start = wal.stream_position()?;
        let Err(failed) = self.write_record(&mut wal, &record) else {
            return Ok(());
        };
        if let Err(undo) = self.rollback(&mut wal, start) {
            self.wal_broken.store(true, Ordering::SeqCst);
            tracing::error!(
                error = %failed,
                rollback = %undo,
                "a failed WAL append could not be rolled back; writes are refused until reopen"
            );
        }
        Err(failed)
    }

    /// Write one whole record and fsync it.
    fn write_record(&self, wal: &mut File, record: &[u8]) -> Result<()> {
        #[cfg(test)]
        if self.wal_torn_fault.trip().is_err() {
            wal.write_all(&record[..record.len() / 2])?;
            return Err(std::io::Error::other("injected torn append").into());
        }
        wal.write_all(record)?;
        #[cfg(test)]
        self.wal_fsync_fault.trip()?;
        wal.sync_all()?;
        Ok(())
    }

    /// Cut the WAL back to `len` bytes, durably, with the cursor at its end.
    fn rollback(&self, wal: &mut File, len: u64) -> Result<()> {
        #[cfg(test)]
        self.wal_rollback_fault.trip()?;
        wal.set_len(len)?;
        wal.seek(SeekFrom::Start(len))?;
        wal.sync_all()?;
        Ok(())
    }

    /// Log and remember a post-publish maintenance failure (or clear the slot
    /// on success) — see [`Self::durable_commit`] for why it never fails the
    /// commit that triggered it.
    fn record_maintenance(&self, seq: u64, outcome: Result<()>) {
        let mut slot = self
            .last_maintenance_error
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match outcome {
            Ok(()) => *slot = None,
            Err(e) => {
                tracing::error!(
                    seq,
                    error = %e,
                    "post-commit flush/compaction failed; the commit is durable, \
                     maintenance is retried on the next commit"
                );
                *slot = Some(e.to_string());
            }
        }
    }

    /// Whether [`Self::open_read_only`] opened this engine.
    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// The guts of `begin_write`, minus the `read_only` check — used by
    /// `begin_write` itself, and by `Engine::with_write_bootstrap` for the
    /// one-time-per-open plane/counters bootstrap (`Database::init`), which
    /// must succeed even when this engine was opened read-only: it's the
    /// engine's own setup, not a caller-initiated write.
    pub(crate) fn begin_write_unchecked(&self) -> Result<NativeWriteTxn<'_>> {
        let ms = self.write_timeout_ms.load(Ordering::Relaxed);
        let gate = self
            .write_gate
            .acquire((ms != 0).then(|| Duration::from_millis(ms)))?;
        let snapshot = self
            .store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .committed_seq;
        Ok(NativeWriteTxn {
            engine: self,
            _gate: gate,
            snapshot,
            buf: BTreeMap::new(),
        })
    }

    /// Apply a batch replicated from a master's WAL (`serve --follow`,
    /// arch/01 §9), landing it at the master's own `seq` rather than
    /// allocating a new one — so a replica's KV content converges
    /// byte-for-byte with its source. Bypasses the public `begin_write` gate
    /// (and so ignores `read_only`) but still serializes through
    /// `write_gate`, exactly like a normal commit.
    pub fn apply_replicated(&self, batch: ReplicatedBatch) -> Result<()> {
        if batch.ops.is_empty() {
            return Ok(());
        }
        let ms = self.write_timeout_ms.load(Ordering::Relaxed);
        let _gate = self
            .write_gate
            .acquire((ms != 0).then(|| Duration::from_millis(ms)))?;
        // Under the gate, so the comparison is against a sequence no other
        // writer can move. Sequences must only advance: a batch landing at or
        // below `committed_seq` would be stamped older than versions already
        // visible (its ops would lose to them in the memtable, and a reader
        // pinned at the current sequence would see it appear mid-snapshot).
        // Refusing is safer than skipping — the follower treats an error as
        // "resync from a fresh snapshot", which re-captures the batch, while a
        // silent skip could drop it for good.
        let committed = self
            .store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .committed_seq;
        if batch.seq <= committed {
            return Err(Error::Conflict(format!(
                "cannot apply replicated batch {}: this replica has already committed \
                 sequence {committed}; sequences must only advance (a full resync is needed)",
                batch.seq
            )));
        }
        let ops: BTreeMap<(u8, Vec<u8>), Op> = batch
            .ops
            .into_iter()
            .map(|op| {
                (
                    (op.table.index() as u8, op.key),
                    op.value.map_or(Op::Del, Op::Put),
                )
            })
            .collect();
        let seq = batch.seq;
        self.durable_commit(seq, ops)?;
        // A master's sequence jumps only when it restores a snapshot, so this
        // store holds none of the history below it, just as the master holds none.
        if seq > committed + 1 {
            self.raise_reclaimed(seq)?;
        }
        Ok(())
    }

    /// Register (or clear, with `None`) the replication observer invoked
    /// after every commit's WAL fsync. `dr-strange-web` wires this to a
    /// broadcast channel once a follower may subscribe; see
    /// `api::Database::on_wal_commit`.
    pub fn set_wal_observer(&self, f: Option<WalObserver>) {
        *self.wal_observer.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }
}

// ---- WAL format ------------------------------------------------------------
//
// A record is `[u32 len][u32 crc32][postcard(WalBatch)]`, all little-endian.
// One record per committed transaction, so replay is all-or-nothing per commit.

// Borrowing (append) vs owning (replay) structs, agreeing on field order and
// wire types (`&[u8]`/`Vec<u8>` serialize identically), so a commit serializes
// its staged ops without copying every key and value.

#[derive(Deserialize)]
struct WalBatch {
    seq: u64,
    ops: Vec<WalOp>,
}

#[derive(Deserialize)]
struct WalOp {
    table: u8,
    key: Vec<u8>,
    /// `None` is a tombstone (delete).
    value: Option<Vec<u8>>,
}

/// ⚠ Borrowed append twin of [`WalBatch`] — field order must match it.
#[derive(Serialize)]
struct WalBatchRef<'a> {
    seq: u64,
    ops: Vec<WalOpRef<'a>>,
}

/// ⚠ Borrowed append twin of [`WalOp`] — field order must match it.
#[derive(Serialize)]
struct WalOpRef<'a> {
    table: u8,
    key: &'a [u8],
    /// `None` is a tombstone (delete).
    value: Option<&'a [u8]>,
}

/// Largest WAL record body the `u32` length prefix can describe.
const MAX_WAL_RECORD_LEN: usize = u32::MAX as usize;

/// The length-prefix value for a record body of `len` bytes, or a typed error
/// when it does not fit: `len as u32` would silently wrap for a >4 GiB batch
/// and write a record whose prefix disagrees with its body, which replay would
/// then treat as a torn tail — losing the commit *after* reporting it durable.
fn wal_record_len(len: usize) -> Result<u32> {
    u32::try_from(len).map_err(|_| {
        Error::InvalidArgument(format!(
            "transaction too large for one WAL record: {len} bytes serialized, \
             the limit is {MAX_WAL_RECORD_LEN} bytes; split the write into smaller batches"
        ))
    })
}

/// One WAL record: length, checksum, then the serialized batch.
///
/// Built whole before the first byte is written, so an oversize batch leaves
/// the WAL exactly as it was.
fn wal_record(batch: &WalBatchRef<'_>) -> Result<Vec<u8>> {
    let body = postcard::to_stdvec(batch).map_err(backend)?;
    let len = wal_record_len(body.len())?;
    let mut record = Vec::with_capacity(8 + body.len());
    record.extend_from_slice(&len.to_le_bytes());
    record.extend_from_slice(&crc32(&body).to_le_bytes());
    record.extend_from_slice(&body);
    Ok(record)
}

/// What a WAL replay found.
struct Replayed {
    /// Byte length of the intact prefix, where the next append begins.
    valid: u64,
    /// Intact records past the damage that ended the prefix.
    stranded: usize,
}

/// The record starting at `pos`, decoded, and the offset just past it; `None`
/// when it is short, fails its checksum or does not decode.
fn record_at(bytes: &[u8], pos: usize) -> Option<(WalBatch, usize)> {
    let header = bytes.get(pos..pos.checked_add(8)?)?;
    let len = u32::from_le_bytes(header[..4].try_into().ok()?) as usize;
    let crc = u32::from_le_bytes(header[4..].try_into().ok()?);
    let body_end = (pos + 8).checked_add(len)?;
    let body = bytes.get(pos + 8..body_end)?;
    if crc32(body) != crc {
        return None;
    }
    let batch = postcard::from_bytes::<WalBatch>(body).ok()?;
    Some((batch, body_end))
}

/// Replay every intact record into `store`, stopping at the first short or
/// checksum-failing one, and count the intact records stranded past it.
fn replay(file: &mut File, store: &mut Store) -> Result<Replayed> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;

    let mut pos = 0usize;
    while let Some((batch, end)) = record_at(&bytes, pos) {
        for op in batch.ops {
            let entry = op.value.map_or(Op::Del, Op::Put);
            store.mem_bytes += 1 + op.key.len() + 8 + entry.value_len();
            store
                .mem
                .insert((op.table, op.key, Reverse(batch.seq)), entry);
        }
        store.committed_seq = store.committed_seq.max(batch.seq);
        pos = end;
    }
    Ok(Replayed {
        valid: pos as u64,
        stranded: stranded_after(&bytes, pos, store.committed_seq),
    })
}

/// How many intact records follow the damage at `from`: the first later offset
/// where a record newer than `after` decodes, then the chain behind it. Every
/// commit is fsynced before the next is written, so a crash tears only the last
/// record and leaves nothing intact behind it; a count above zero is damage.
fn stranded_after(bytes: &[u8], from: usize, after: u64) -> usize {
    for start in from + 1..bytes.len() {
        if let Some((batch, mut end)) = record_at(bytes, start)
            && batch.seq > after
        {
            let mut count = 1;
            while let Some((_, next)) = record_at(bytes, end) {
                count += 1;
                end = next;
            }
            return count;
        }
    }
    0
}

/// The CRC-32 table for the IEEE 802.3 polynomial, reflected — built at
/// compile time, so this costs nothing at run time and needs no dependency.
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// The same table advanced by one byte, eight times over: entry `k` answers
/// "what does this byte become once `k` more bytes follow it". That is what
/// lets the loop below consume eight bytes per iteration instead of one —
/// slice-by-8, the standard dependency-free way to compute this CRC.
const CRC32_SLICE8: [[u32; 256]; 8] = {
    let mut tables = [[0u32; 256]; 8];
    tables[0] = CRC32_TABLE;
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let prev = tables[k - 1][i];
            tables[k][i] = (prev >> 8) ^ CRC32_TABLE[(prev & 0xff) as usize];
            i += 1;
        }
        k += 1;
    }
    tables
};

/// CRC-32 (IEEE 802.3 polynomial) over `bytes` — the WAL's per-batch trailer,
/// every SST block's, and the verification both do on the way back in.
///
/// Table-driven rather than bitwise, eight bytes at a time. It was bitwise,
/// "not a throughput bottleneck at this phase", and a profile of a 600k-row
/// bulk load then put **25% of all CPU in `seal_block`** — eight shift/xor
/// rounds per byte over every block of a ~100 MB flush, plus the WAL body on
/// every commit.
///
/// Measured on one machine over 100 MB: 0.21 GB/s bitwise, 0.41 GB/s a byte
/// at a time, 1.17 GB/s like this. There is roughly another 10x in
/// `PCLMULQDQ`, which is a dependency and an `is_x86_feature_detected!`
/// branch; this is the fastest shape that is still portable Rust anyone can
/// read.
///
/// Same polynomial, same reflection, so every byte it produces is what the
/// bitwise version produced: the on-disk format is untouched and a file
/// written by either reads under the other. The x86 `crc32` instruction is no
/// help here — it computes CRC-32C, a different polynomial.
/// `crc32_matches_the_bitwise_reference` holds that claim to the old code
/// rather than to this comment, including at the lengths either side of the
/// eight-byte stride.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    let (blocks, tail) = bytes.as_chunks::<8>();
    for c in blocks {
        let lo = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
        let hi = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        crc = CRC32_SLICE8[7][(lo & 0xff) as usize]
            ^ CRC32_SLICE8[6][((lo >> 8) & 0xff) as usize]
            ^ CRC32_SLICE8[5][((lo >> 16) & 0xff) as usize]
            ^ CRC32_SLICE8[4][((lo >> 24) & 0xff) as usize]
            ^ CRC32_SLICE8[3][(hi & 0xff) as usize]
            ^ CRC32_SLICE8[2][((hi >> 8) & 0xff) as usize]
            ^ CRC32_SLICE8[1][((hi >> 16) & 0xff) as usize]
            ^ CRC32_SLICE8[0][((hi >> 24) & 0xff) as usize];
    }
    for &b in tail {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ b as u32) & 0xff) as usize];
    }
    !crc
}
