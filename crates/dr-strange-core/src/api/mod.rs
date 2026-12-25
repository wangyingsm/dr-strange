//! Public API layer (arch/04): `Database`, `PlaneHandle`, `WriteTxn`, and the
//! read [`QueryBuilder`]. The only surface wrappers may use. Covers writes
//! (create/delete/mutate, external keys, batched ids) and the M2 query
//! engine (scan/seek → expand/filter/sort/limit → nodes/ids/count/select).
//!
//! Engine dispatch: graph logic lives in `storage::graph` and query execution
//! in `compute::exec`, both written against `&dyn` seams (transactions,
//! `GraphReader`); this layer only chooses the backend (a small enum — the
//! one place that knows concrete engine types) and owns transaction and
//! reader lifecycles.

/// Decoded-object cache between storage and computation (arch/02) — owned by
/// this layer since the API's reader lifecycle is what scopes it; re-exported
/// at the crate root so the public `dr_strange_core::cache` path is unchanged.
pub mod cache;

// `Path` is only referenced by the backend-gated `open`; `PathBuf` is used
// unconditionally (sidecar fields), so import them separately to avoid an
// unused-import warning in a no-backend build (e.g. dr-strange-llm's).
#[cfg(any(feature = "redb-backend", feature = "native-backend"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

use ahash::AHashSet;

use crate::cache::{CachedReader, GraphCache, GraphReader};
use crate::compute::algo::{
    self, CyclesOptions, LouvainOptions, PageRankOptions, ShortestPathOptions, TopoSortOptions,
};
use std::collections::BTreeMap;

use crate::compute::catalog::{self, CatalogSnapshot, PlaneCounters};
use crate::compute::exec::{self, Table};
use crate::compute::expr::{Expr, score};
use crate::compute::hybrid::{
    self, GraphChannel, HybridHit, HybridSpec, HybridWeights, KeywordChannel, VectorChannel,
};
use crate::compute::plan::{
    Algo, LogicalPlan, ProjItem, Projection, SortKey, Source, Step, TupleSortKey,
};
use crate::error::{Error, Result};
pub use crate::index::VectorIndexInfo;
use crate::index::VectorRegistry;
use crate::keyword::KeywordRegistry;
use crate::storage::engine::{ReadTransaction, StorageEngine, TableId, WriteTransaction};
#[cfg(feature = "native-backend")]
use crate::storage::engine::{ReplicatedBatch, WalObserver};
use crate::storage::graph::{
    self, BulkEdge, BulkEdgeById, BulkNode, BulkStats, IdAllocator, OnConflict,
};
use crate::storage::memory::{MemoryEngine, MemoryWriteTxn};
#[cfg(feature = "native-backend")]
use crate::storage::native::{NativeEngine, NativeWriteTxn, WalRecovery};
#[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
use crate::storage::redb_backend::{RedbEngine, RedbWriteTxn};
use crate::storage::vector::{IndexWidth, Metric};
use crate::text::Language;
use crate::types::{
    Dir, EXPIRES_AT, EdgeId, EdgeRecord, Neighbor, NodeId, NodeRecord, PlaneId, PropDesc,
    PropValue, Properties, QueryRecord,
};

mod snapshot;
pub use snapshot::SnapshotStats;

enum Engine {
    // Boxed: the memory engine embeds its tables inline and dwarfs the redb
    // handle (clippy::large_enum_variant).
    Memory(Box<MemoryEngine>),
    #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
    Redb(RedbEngine),
    #[cfg(feature = "native-backend")]
    Native(Box<NativeEngine>),
}

impl Engine {
    fn with_read<T>(&self, f: impl FnOnce(&dyn ReadTransaction) -> Result<T>) -> Result<T> {
        match self {
            Engine::Memory(e) => f(&e.begin_read()?),
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            Engine::Redb(e) => f(&e.begin_read()?),
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => f(&e.begin_read()?),
        }
    }

    fn set_write_timeout(&self, timeout: Option<std::time::Duration>) {
        match self {
            Engine::Memory(e) => e.set_write_timeout(timeout),
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            Engine::Redb(e) => e.set_write_timeout(timeout),
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => e.set_write_timeout(timeout),
        }
    }

    /// Runs `f` in a write transaction and commits iff it succeeded. Every
    /// committed write bumps the commit sequence (arch/02 §3) so the cache's
    /// version stamp advances — coarse invalidation: any write logically
    /// flushes the cache for subsequent snapshots.
    fn with_write<T>(&self, f: impl FnOnce(&mut dyn WriteTransaction) -> Result<T>) -> Result<T> {
        // One body per backend (the concrete txn type differs); a macro keeps
        // them identical. Only one arm runs, so consuming `f` in each is fine.
        macro_rules! run {
            ($e:expr) => {{
                let mut txn = $e.begin_write()?;
                let out = f(&mut txn)?;
                graph::bump_commit_seq(&mut txn)?;
                graph::write_commit_time(&mut txn, now_millis())?;
                txn.commit()?;
                Ok(out)
            }};
        }
        match self {
            Engine::Memory(e) => run!(e),
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            Engine::Redb(e) => run!(e),
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => run!(e),
        }
    }

    /// Like [`with_write`](Self::with_write) but WITHOUT bumping the commit
    /// sequence or stamping the commit time: for writes that change nothing a
    /// graph read can see. The commit sequence is the cache's version stamp
    /// (arch/02 §3), and bumping it is a whole-cache flush — so a write that
    /// only touches bookkeeping (the query history) must not, or every query
    /// run evicts the working set the next query wants. Honours `read_only`
    /// like `with_write` does: the bookkeeping is still a caller's write.
    fn with_write_unstamped<T>(
        &self,
        f: impl FnOnce(&mut dyn WriteTransaction) -> Result<T>,
    ) -> Result<T> {
        macro_rules! run {
            ($e:expr) => {{
                let mut txn = $e.begin_write()?;
                let out = f(&mut txn)?;
                txn.commit()?;
                Ok(out)
            }};
        }
        match self {
            Engine::Memory(e) => run!(e),
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            Engine::Redb(e) => run!(e),
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => run!(e),
        }
    }

    /// Whether this is a replica's engine, which only its master writes.
    fn is_read_only(&self) -> bool {
        match self {
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => e.is_read_only(),
            _ => false,
        }
    }

    /// Like [`with_write`](Self::with_write), but bypasses `read_only`
    /// (native-only, via `begin_write_unchecked`). Used only by
    /// [`Database::init`]'s one-time-per-open plane/counters bootstrap,
    /// which must succeed even on a read-only-opened (`serve --follow`)
    /// database — it's the engine's own setup, not a caller's write.
    fn with_write_bootstrap<T>(
        &self,
        f: impl FnOnce(&mut dyn WriteTransaction) -> Result<T>,
    ) -> Result<T> {
        macro_rules! run {
            ($begin:expr) => {{
                let mut txn = $begin?;
                let out = f(&mut txn)?;
                graph::bump_commit_seq(&mut txn)?;
                graph::write_commit_time(&mut txn, now_millis())?;
                txn.commit()?;
                Ok(out)
            }};
        }
        match self {
            Engine::Memory(e) => run!(e.begin_write()),
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            Engine::Redb(e) => run!(e.begin_write()),
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => run!(e.begin_write_unchecked()),
        }
    }

    /// Like [`with_write`](Self::with_write) but WITHOUT bumping the commit
    /// sequence — the caller sets it explicitly. Used only by snapshot restore
    /// (ROADMAP §6), which must land the source's exact commit sequence so the
    /// restored sidecars (stamped with it) stay valid. Bypasses `read_only`
    /// (native-only, via `begin_write_unchecked`) since restoring a snapshot
    /// is precisely how a `serve --follow` replica (arch/01 §9) bootstraps —
    /// the one write path a read-only-opened database is meant to accept.
    ///
    /// `f` also returns the sequence the write should land at (or above): on
    /// the native engine the batch is committed at `max(next, that)`, so a
    /// replica's store stands at its master's sequence once the restore is
    /// in and the master's next live batch is accepted by `apply_replicated`
    /// instead of being refused as a replay. The other engines have no
    /// replication and allocate as usual.
    fn with_write_raw<T>(
        &self,
        f: impl FnOnce(&mut dyn WriteTransaction) -> Result<(T, u64)>,
    ) -> Result<T> {
        match self {
            Engine::Memory(e) => {
                let mut txn = e.begin_write()?;
                let (out, _) = f(&mut txn)?;
                txn.commit()?;
                Ok(out)
            }
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            Engine::Redb(e) => {
                let mut txn = e.begin_write()?;
                let (out, _) = f(&mut txn)?;
                txn.commit()?;
                Ok(out)
            }
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => {
                let mut txn = e.begin_write_unchecked()?;
                let (out, land_at) = f(&mut txn)?;
                txn.commit_at_least(land_at)?;
                Ok(out)
            }
        }
    }

    /// Runs `f` over a read transaction pinned to a past commit `snapshot`
    /// (time-travel / AS OF). Native-only — only the LSM engine keeps prior
    /// versions — so the whole method is gated to it; a memory database (the
    /// one other variant a native build can hold) has no history and errors.
    #[cfg(feature = "native-backend")]
    fn with_read_at<T>(
        &self,
        snapshot: u64,
        f: impl FnOnce(&dyn ReadTransaction) -> Result<T>,
    ) -> Result<T> {
        match self {
            Engine::Native(e) => f(&e.begin_read_at(snapshot)?),
            Engine::Memory(_) => Err(no_time_travel()),
        }
    }

    /// The latest committed sequence, and the oldest sequence retention keeps
    /// queryable — the inclusive snapshot window `[floor, latest]` time-travel
    /// may address. Native-only.
    #[cfg(feature = "native-backend")]
    fn snapshot_window(&self) -> Result<(u64, u64)> {
        match self {
            Engine::Native(e) => Ok((e.retained_floor(), e.committed_seq())),
            Engine::Memory(_) => Err(no_time_travel()),
        }
    }

    /// Apply a batch replicated from another engine's WAL (`serve --follow`,
    /// arch/01 §9), landing it at the batch's own sequence. Native-only — the
    /// WAL this replicates is a native-engine concept.
    #[cfg(feature = "native-backend")]
    fn apply_replicated(&self, batch: ReplicatedBatch) -> Result<()> {
        match self {
            Engine::Native(e) => e.apply_replicated(batch),
            Engine::Memory(_) => Err(no_replication()),
        }
    }

    /// Refuse every snapshot before the latest commit: a restore wrote the
    /// whole store at it, so nothing earlier is this store's history. A no-op
    /// on an engine that keeps no history.
    fn history_starts_now(&self) -> Result<()> {
        match self {
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => e.raise_reclaimed(e.committed_seq()),
            _ => Ok(()),
        }
    }

    /// Register (`Some`) or clear (`None`) the observer invoked after every
    /// commit's WAL fsync. Native-only.
    #[cfg(feature = "native-backend")]
    fn set_wal_observer(&self, f: Option<WalObserver>) -> Result<()> {
        match self {
            Engine::Native(e) => {
                e.set_wal_observer(f);
                Ok(())
            }
            Engine::Memory(_) => Err(no_replication()),
        }
    }
}

/// The error a memory database returns for a time-travel request (no history).
#[cfg(feature = "native-backend")]
fn no_time_travel() -> Error {
    Error::InvalidArgument(
        "time-travel (AS OF) needs an on-disk native database; this one is in memory".into(),
    )
}

/// The error a memory database returns for a WAL-replication request.
#[cfg(feature = "native-backend")]
fn no_replication() -> Error {
    Error::Unsupported(
        "WAL replication needs an on-disk native database; this one is in memory".into(),
    )
}

/// An embedded dr-strange database. Cheap to share behind `&`; all reads run
/// on stable snapshots; writes serialize on the backend's single writer.
/// Cross-query decoded-object cache budget (arch/02 §4). Modest by default —
/// embedded-library ethos; a host can size it up when it wants to.
const CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Current wall-clock time as unix-epoch milliseconds, stamped on each commit
/// for time-addressed time-travel. Saturates to `0` on the (impossible)
/// pre-epoch clock so the commit never fails on a clock quirk.
fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Shortest array taken for an embedding on width alone. Real models do not
/// produce anything narrower — the smallest published widths, Matryoshka
/// truncations, are 32 and 64 — while arrays of two to a dozen numbers are
/// ordinary data: scores, coordinates, a week of counts. Below this a numeric
/// array is only read as an embedding when it is exactly as wide as the
/// index's own vectors, and `{"$vector": [...]}` always says it outright.
const MIN_INFERRED_DIM: usize = 16;

/// The numbers in a numeric array, or `None` if the value is not one. An
/// empty array is not: a 0-wide vector indexes nothing, so a caller sending
/// `[]` more likely means an empty list.
fn numeric_array(value: &PropValue) -> Option<Vec<f32>> {
    let PropValue::List(items) = value else {
        return None;
    };
    if items.is_empty() {
        return None;
    }
    items
        .iter()
        .map(|i| match i {
            PropValue::Int(n) => Some(*n as f32),
            PropValue::Float(f) => Some(*f as f32),
            _ => None,
        })
        .collect()
}

/// A numeric array read as the embedding it is meant to be, given the width
/// the index it would land in is held to — what its declaration fixed, or
/// what it already holds ([`VectorIndexInfo::required_width`]).
///
/// Width is the only evidence available, so it decides: an array as wide as
/// that is one of them, whatever that width is, and otherwise only something
/// at least [`MIN_INFERRED_DIM`] wide is read as an embedding. A shorter
/// array that matches nothing stays the list it was written as — guessing
/// there would turn a handful of scores into a vector and wrong-size the
/// index for every real embedding after it.
fn as_embedding(value: &PropValue, required: Option<usize>) -> Option<Vec<f32>> {
    let numbers = numeric_array(value)?;
    let fits = required == Some(numbers.len());
    (fits || numbers.len() >= MIN_INFERRED_DIM).then_some(numbers)
}

/// Refuses a declared width the vectors already under `(label, property)`
/// contradict (#123).
///
/// Declaring a width does not re-embed anything, so a width the stored
/// vectors disagree with would refuse every write that matches what is
/// already indexed — the index's own content would be unwritable. An empty
/// pair has nothing to contradict and takes any width.
fn refuse_width_against_store(
    held: IndexWidth,
    dim: usize,
    label: &str,
    property: &str,
) -> Result<()> {
    let complaint = match held {
        IndexWidth::Uniform(d) if d != dim => {
            format!("it already holds {d}-wide vectors")
        }
        IndexWidth::Mixed => "it already holds vectors of more than one width".to_string(),
        _ => return Ok(()),
    };
    Err(Error::InvalidArgument(format!(
        "cannot declare the vector index on ({label}, {property}) {dim}-wide: {complaint}, and \
         declaring a width does not re-embed them — every write matching what is already \
         indexed would be refused instead. Re-embed those nodes at {dim}, or declare the index \
         without a width."
    )))
}

/// A past point to read the graph at — the address for a time-travel (AS OF)
/// query (ROADMAP §4). Resolved to a storage snapshot by the native backend,
/// the only engine that keeps the history AS OF needs — hence gated to it. Both
/// forms use "at or before" semantics: a value between two commits resolves to
/// the latest commit that is not after it.
#[cfg(feature = "native-backend")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsOf {
    /// A commit sequence, as returned by [`Database::commit_seq`].
    Seq(u64),
    /// A wall-clock instant in unix-epoch milliseconds.
    Time(i64),
}

/// Whether a [`Change`] is a node or an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChangeKind {
    Node,
    Edge,
}

/// What happened to an entity in a committed transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeOp {
    Created,
    Updated,
    Deleted,
}

/// One node or edge that changed in a commit (ROADMAP §5 change feed). For a
/// `Created`/`Updated` node or edge the full committed record is attached, with
/// embeddings and `_`-prefixed internal/provenance properties stripped; a
/// `Deleted` change carries only the id (the record is gone) — pair it with a
/// time-travel read `as_of(seq - 1)` to recover the pre-delete state.
#[derive(Debug, Clone)]
pub struct Change {
    pub kind: ChangeKind,
    pub op: ChangeOp,
    /// Node id or edge id.
    pub id: u64,
    /// The node's labels (empty for edges, and for a deleted node whose record
    /// is already gone) — the granularity a `plane + label` subscription filters on.
    pub labels: Vec<String>,
    /// The committed node record for a node create/update (sanitized).
    pub node: Option<NodeRecord>,
    /// The committed edge record for an edge create/update (sanitized).
    pub edge: Option<EdgeRecord>,
}

/// The set of changes a single commit produced, tagged with the plane and the
/// commit sequence they landed at (ROADMAP §5). Delivered to a [`Database`]
/// change observer registered with [`Database::on_change`].
#[derive(Debug, Clone)]
pub struct ChangeSet {
    pub plane: PlaneId,
    /// The commit sequence these changes landed at (as [`Database::commit_seq`]).
    pub seq: u64,
    pub changes: Vec<Change>,
    /// A very large commit's change list was capped; some changes are omitted.
    pub truncated: bool,
}

/// A registered commit-time change observer. Invoked synchronously on the
/// committing thread, so it must be cheap and non-blocking — the web layer just
/// forwards into a broadcast channel.
type ChangeObserver = Arc<dyn Fn(ChangeSet) + Send + Sync>;

/// Most a single commit's change feed carries in full detail; beyond this the
/// set is truncated (best-effort — a bulk load shouldn't read back thousands of
/// records at commit just to notify).
const CHANGE_DETAIL_CAP: usize = 256;

/// A write txn's buffered change-feed mutations (ROADMAP §5), bounded at the
/// source: once [`CHANGE_DETAIL_CAP`] distinct entities are tracked, a
/// mutation of a *new* entity is not buffered at all — only `overflowed` is
/// set — so a million-node bulk load buffers 256 tuples, not a million that
/// commit would collapse and then throw away. Entities already tracked keep
/// receiving their later ops, so a create-then-delete within the cap still
/// cancels correctly.
#[derive(Default)]
struct ChangeBuffer {
    entries: Vec<(ChangeKind, u64, ChangeOp)>,
    tracked: AHashSet<(ChangeKind, u64)>,
    overflowed: bool,
}

impl ChangeBuffer {
    fn push(&mut self, kind: ChangeKind, id: u64, op: ChangeOp) {
        if self.tracked.contains(&(kind, id)) {
            self.entries.push((kind, id, op));
        } else if self.tracked.len() < CHANGE_DETAIL_CAP {
            self.tracked.insert((kind, id));
            self.entries.push((kind, id, op));
        } else {
            self.overflowed = true;
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty() && !self.overflowed
    }
}

pub struct Database {
    engine: Engine,
    /// In-memory vector indexes (arch/01 §5). On open, loaded from the `.hnsw`
    /// sidecar when fresh, else rebuilt from the KV; read-locked during queries
    /// (for the whole terminal, so a plan sees one registry state), write-locked
    /// at commit — after the KV is durable — to apply the coherence events a
    /// write transaction buffered. A long query therefore delays a concurrent
    /// commit's return, not its durability (arch/04 §3).
    indexes: RwLock<VectorRegistry>,
    /// In-memory BM25 keyword indexes (ROADMAP §2). Managed exactly like
    /// `indexes`: sidecar-loaded when fresh else rebuilt, write-locked at commit
    /// to apply buffered text changes.
    keywords: RwLock<KeywordRegistry>,
    /// Cross-query, seq-stamped decoded-record cache (arch/02 §3). Memory-only;
    /// rebuilt cold on open, so it never holds durable state.
    cache: GraphCache,
    /// Where the HNSW sidecar lives (the `.hnsw` file beside the database), or
    /// `None` for an in-memory database. Loaded on open when fresh; saved
    /// best-effort on drop.
    sidecar: Option<PathBuf>,
    /// The `.bm25` keyword sidecar beside the database, or `None` in-memory.
    keyword_sidecar: Option<PathBuf>,
    /// Set when a vector-index event could not be applied after its commit
    /// was already durable (see [`WriteTxn::commit`]). The KV is still the
    /// truth; the in-memory HNSW registry is not, so it must not be persisted
    /// as a sidecar stamped with the current sequence — a later open would
    /// load the divergence back instead of rebuilding from the KV. Sticky
    /// for the life of this handle; the next open rebuilds and clears it.
    indexes_diverged: std::sync::atomic::AtomicBool,
    /// A commit-time change observer (ROADMAP §5), set by a host that wants a
    /// change feed (the web layer forwards it to WebSocket subscribers). `None`
    /// ⇒ commits skip building change sets entirely.
    change_observer: RwLock<Option<ChangeObserver>>,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let backend = match self.engine {
            Engine::Memory(_) => "memory",
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            Engine::Redb(_) => "redb",
            #[cfg(feature = "native-backend")]
            Engine::Native(_) => "native",
        };
        f.debug_struct("Database")
            .field("backend", &backend)
            .finish()
    }
}

/// The HNSW sidecar path for a database file: the file name with `.hnsw`
/// appended (e.g. `graph.drsg` → `graph.drsg.hnsw`), so it sits beside the DB
/// and never collides with it.
#[cfg(any(feature = "redb-backend", feature = "native-backend"))]
fn sidecar_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".hnsw");
    PathBuf::from(name)
}

/// The BM25 keyword sidecar path for a database file (`graph.drsg` →
/// `graph.drsg.bm25`), beside the DB and the `.hnsw` sidecar.
#[cfg(any(feature = "redb-backend", feature = "native-backend"))]
fn keyword_sidecar_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".bm25");
    PathBuf::from(name)
}

impl Drop for Database {
    /// Persist the index sidecars so the next open can skip the
    /// rebuild-from-KV. See [`Database::save_sidecars`].
    fn drop(&mut self) {
        self.save_sidecars();
    }
}

impl Database {
    /// Persist the vector and keyword indexes to their sidecars, stamped with
    /// the current commit sequence, so the next open loads instead of
    /// rebuilding from the KV. Best-effort: the registries are kept coherent
    /// with each committed write, so the stamp is always valid; any failure
    /// just means the next open rebuilds (still correct).
    ///
    /// Runs from `Drop` — but callers holding the database in an `Arc` that
    /// never reaches zero (a server whose watcher thread loops forever) must
    /// call it explicitly at shutdown, or every restart pays the rebuild.
    pub fn save_sidecars(&self) {
        let seq = match self.engine.with_read(|txn| graph::read_commit_seq(txn)) {
            Ok(seq) => seq,
            Err(_) => return, // no meta ⇒ nothing coherent to stamp
        };
        if let Some(path) = self.sidecar.clone() {
            if self.indexes_diverged() {
                // A diverged registry must not be persisted at this seq. The
                // file on disk (if any) carries an older stamp and would be
                // rejected anyway; removing it makes the rebuild certain
                // rather than an accident of stamping.
                tracing::warn!(
                    path = %path.display(),
                    "HNSW registry diverged from the KV after a commit; not saving the \
                     sidecar so the next open rebuilds it"
                );
                if let Err(e) = std::fs::remove_file(&path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(error = %e, path = %path.display(), "failed to remove stale HNSW sidecar");
                }
            } else if let Err(e) = self.indexes().save_sidecar(&path, seq) {
                tracing::warn!(error = %e, path = %path.display(), "failed to write HNSW sidecar");
            }
        }
        if let Some(path) = self.keyword_sidecar.clone()
            && let Err(e) = self.keywords().save_sidecar(&path, seq)
        {
            tracing::warn!(error = %e, path = %path.display(), "failed to write BM25 sidecar");
        }
    }

    /// Opens (creating if needed) an on-disk database at `path`, using whichever
    /// storage backend the crate features select (`native-backend` takes
    /// precedence over `redb-backend`). Requires a backend feature; a
    /// no-backend build has the in-memory engine only.
    #[cfg(any(feature = "redb-backend", feature = "native-backend"))]
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        #[cfg(feature = "native-backend")]
        let engine = Engine::Native(Box::new(NativeEngine::open(path)?));
        #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
        let engine = Engine::Redb(RedbEngine::open(path)?);
        let db = Self::init(
            engine,
            Some(sidecar_path(path)),
            Some(keyword_sidecar_path(path)),
        )?;
        tracing::info!(path = %path.display(), "opened database");
        Ok(db)
    }

    /// Opens (creating if needed) an on-disk database at `path` in read-only
    /// mode: [`Error::ReadOnly`] on any write attempt, for the handle's whole
    /// lifetime (`serve --follow`, arch/01 §9 — a replica never gets
    /// promoted, so this needs no runtime toggle). [`Self::apply_replicated`]
    /// is the one write path unaffected by it. Native-only — replication
    /// mirrors the native engine's own WAL.
    #[cfg(feature = "native-backend")]
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_read_only_with(path, WalRecovery::default())
    }

    /// [`Self::open`] on the native engine, choosing what a WAL damaged
    /// before its end does to the open.
    #[cfg(feature = "native-backend")]
    pub fn open_with(path: impl AsRef<Path>, recovery: WalRecovery) -> Result<Self> {
        let path = path.as_ref();
        let engine = Engine::Native(Box::new(NativeEngine::open_with(path, recovery)?));
        let db = Self::init(
            engine,
            Some(sidecar_path(path)),
            Some(keyword_sidecar_path(path)),
        )?;
        tracing::info!(path = %path.display(), "opened database");
        Ok(db)
    }

    /// [`Self::open_read_only`], choosing what a WAL damaged before its end
    /// does to the open.
    #[cfg(feature = "native-backend")]
    pub fn open_read_only_with(path: impl AsRef<Path>, recovery: WalRecovery) -> Result<Self> {
        let path = path.as_ref();
        let engine = Engine::Native(Box::new(NativeEngine::open_read_only_with(path, recovery)?));
        let db = Self::init(
            engine,
            Some(sidecar_path(path)),
            Some(keyword_sidecar_path(path)),
        )?;
        tracing::info!(path = %path.display(), "opened database (read-only replica)");
        Ok(db)
    }

    /// Apply a batch replicated from another engine's WAL, landing it at the
    /// batch's own commit sequence rather than allocating a new one — so a
    /// replica's KV content converges byte-for-byte with its source
    /// (`serve --follow`, arch/01 §9). Native-only.
    ///
    /// The batch may change graph data without moving the commit sequence the
    /// cache stamps with (a replicated restore lands the source's sequence,
    /// which this replica may already have stamped entries at), so the cache
    /// is dropped after every applied batch: a replica's cache is warm between
    /// batches, never across one.
    ///
    /// The live HNSW and BM25 registries are mirrored too, from the raw ops:
    /// the batch names the node rows it wrote, and their records after the
    /// apply say what each declared index should hold for them. Without this
    /// a follower's searches stayed frozen at whatever it rebuilt on open.
    /// As on a local commit, a mirror failure after the durable apply is
    /// logged and recorded as a divergence, never returned: the batch has
    /// landed, and an `Err` here would make the follower resync for an
    /// index the next open rebuilds anyway.
    #[cfg(feature = "native-backend")]
    pub fn apply_replicated(&self, batch: ReplicatedBatch) -> Result<()> {
        let touched = ReplicatedIndexWork::from_ops(&batch.ops);
        self.engine.apply_replicated(batch)?;
        self.cache.invalidate_all();
        if let Err(e) = self.mirror_replicated(touched) {
            tracing::error!(
                error = %e,
                "mirroring a replicated batch into the index registries failed; \
                 they have diverged from the KV and will be rebuilt on the next open"
            );
            self.note_index_divergence();
        }
        Ok(())
    }

    /// Bring the live registries in step with a batch already applied to the
    /// KV. A declaration change (rare) rebuilds both registries outright —
    /// that is what the master did for the one it declared, and it keeps
    /// the two databases' registries built the same way. Otherwise every
    /// node row the batch wrote is re-derived: dropped from every index,
    /// then re-inserted for each declared index its current record carries
    /// the label and a fitting value for — the same rule `WriteTxn` applies
    /// event by event, but computed from the landed state, which is the only
    /// thing a raw batch tells us.
    #[cfg(feature = "native-backend")]
    fn mirror_replicated(&self, work: ReplicatedIndexWork) -> Result<()> {
        if work.is_empty() {
            return Ok(());
        }
        // Same lock order as `with_reader` (vectors, then keywords).
        let mut vectors = self.indexes_mut();
        let mut keywords = self.keywords_mut();
        if work.declarations_changed {
            return self.engine.with_read(|txn| {
                vectors.rebuild_from(txn)?;
                keywords.rebuild_from(txn)
            });
        }
        for plane in &work.dropped_planes {
            vectors.drop_plane(*plane);
            keywords.drop_plane(*plane);
        }
        self.engine.with_read(|txn| {
            for (plane, node) in &work.nodes {
                vectors.remove_node(*node)?;
                keywords.remove_node(*node);
                let Some(record) = graph::get_node(txn, *plane, *node)? else {
                    continue;
                };
                let has = |label: &str| record.labels.iter().any(|l| l == label);
                for (label, property, _metric) in vectors.declared(*plane) {
                    if has(&label)
                        && let Some(PropValue::Vector(v)) =
                            record.properties.get(&property).map(|p| &p.value)
                    {
                        vectors.upsert(*plane, &label, &property, *node, v)?;
                    }
                }
                for (label, property, _language) in keywords.declared(*plane) {
                    if has(&label)
                        && let Some(PropValue::Str(text)) =
                            record.properties.get(&property).map(|p| &p.value)
                    {
                        keywords.upsert(*plane, &label, &property, *node, text);
                    }
                }
            }
            Ok(())
        })
    }

    /// Register a replication observer, invoked synchronously right after
    /// every commit's WAL fsync (`serve --follow`, arch/01 §9) — same
    /// contract as the `ChangeSet` observer below: cheap and non-blocking,
    /// the web layer just forwards into a broadcast channel. Replaces any
    /// previously registered observer. Native-only.
    #[cfg(feature = "native-backend")]
    pub fn on_wal_commit(&self, f: impl Fn(ReplicatedBatch) + Send + Sync + 'static) -> Result<()> {
        self.engine.set_wal_observer(Some(Arc::new(f)))
    }

    /// Bound how long a write transaction waits for the single writer slot
    /// before failing with [`Error::Timeout`]. `None` (the default) waits
    /// forever.
    ///
    /// Takes `&self` so a server can set it through the shared
    /// `Arc<Database>` it already holds. Applies to transactions started
    /// after the call; one already waiting keeps the bound it began with.
    ///
    /// Unbounded is right for an embedded database, where the caller is the
    /// only writer and waiting is simply correctness. Anything serving
    /// several clients from one process should set a bound — otherwise one
    /// long `bulk_load` or `digest` blocks every other writer for as long as
    /// it runs, with nothing to tell them why (arch/08 §4.2).
    pub fn set_write_timeout(&self, timeout: Option<std::time::Duration>) {
        self.engine.set_write_timeout(timeout);
    }

    /// A fresh, empty in-memory database (tests, scratch work).
    pub fn in_memory() -> Result<Self> {
        Self::init(Engine::Memory(Box::default()), None, None)
    }

    fn init(
        engine: Engine,
        sidecar: Option<PathBuf>,
        keyword_sidecar: Option<PathBuf>,
    ) -> Result<Self> {
        // The commit sequence of the data as last persisted — read BEFORE
        // any bootstrap write, since every write bumps the sequence (arch/02
        // §3). This is the value the sidecar was stamped with on the previous
        // drop. A brand-new database has no meta yet (read errors) and no
        // sidecar to match anyway → `None`.
        let prior_seq = engine.with_read(|txn| graph::read_commit_seq(txn)).ok();
        // Open is idempotent: a database that is already initialised, at the
        // current format, with a sound counters row per plane, is opened without a
        // single write, so its commit sequence is exactly what the last
        // writer left. That matters for a replica (`serve --follow`): its
        // sequence is the master's, landed by `apply_replicated`, and a local
        // bootstrap commit per open would run it ahead of the master's, so
        // that the next replicated batch moves it backwards. Only what a
        // read shows to be missing is written, in one commit.
        // The recount of rows an older version wrote is left to the master for
        // the same reason: its commit reaches the replica as a batch.
        let recount = !engine.is_read_only() && engine.with_read(|txn| Self::needs_recount(txn))?;
        let needs_bootstrap = recount || engine.with_read(|txn| Self::needs_bootstrap(txn))?;
        if needs_bootstrap {
            engine.with_write_bootstrap(|txn| {
                graph::init(txn)?;
                // Backfill: a database written before summary counters
                // existed has no rows — count each such plane once, here, so
                // every later dashboard read is a point lookup (arch/03 §5).
                for (plane, _name) in graph::list_planes(txn)? {
                    let key = crate::storage::keys::counters_key(plane);
                    if recount || txn.get(TableId::Meta, &key)?.is_none() {
                        let counted = catalog::count(txn, plane)?;
                        txn.put(TableId::Meta, &key, &counted.encode())?;
                    }
                }
                if recount {
                    txn.put(
                        TableId::Meta,
                        crate::storage::keys::META_COUNTERS_DISTINCT,
                        &[1],
                    )?;
                }
                Ok(())
            })?;
        }
        // Vector indexes (arch/01 §5): load the HNSW sidecar when it is fresh
        // (its stamped commit sequence equals the data's), else rebuild from
        // the KV — the KV is always the source of truth, the sidecar only a
        // cache.
        let mut registry = match sidecar.as_deref().zip(prior_seq).and_then(|(p, seq)| {
            let reg = VectorRegistry::load_sidecar(p, seq);
            if reg.is_some() {
                tracing::info!(path = %p.display(), "loaded HNSW sidecar");
            }
            reg
        }) {
            Some(reg) => reg,
            None => {
                let started = std::time::Instant::now();
                let mut reg = VectorRegistry::new();
                engine.with_read(|txn| reg.rebuild_from(txn))?;
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "rebuilt vector indexes from the KV (HNSW sidecar missing or stale)"
                );
                reg
            }
        };
        // A sidecar carries the built graphs, not the declarations — the
        // declared widths come from the KV either way.
        engine.with_read(|txn| registry.adopt_declared_widths(txn))?;
        // Keyword indexes (ROADMAP §2): same fresh-sidecar-else-rebuild dance.
        let keywords = match keyword_sidecar
            .as_deref()
            .zip(prior_seq)
            .and_then(|(p, seq)| {
                let reg = KeywordRegistry::load_sidecar(p, seq);
                if reg.is_some() {
                    tracing::info!(path = %p.display(), "loaded BM25 sidecar");
                }
                reg
            }) {
            Some(reg) => reg,
            None => {
                let started = std::time::Instant::now();
                let mut reg = KeywordRegistry::new();
                engine.with_read(|txn| reg.rebuild_from(txn))?;
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "rebuilt keyword indexes from the KV (BM25 sidecar missing or stale)"
                );
                reg
            }
        };
        Ok(Self {
            engine,
            indexes: RwLock::new(registry),
            keywords: RwLock::new(keywords),
            cache: GraphCache::new(CACHE_BYTES),
            sidecar,
            keyword_sidecar,
            indexes_diverged: std::sync::atomic::AtomicBool::new(false),
            change_observer: RwLock::new(None),
        })
    }

    /// The current commit sequence (arch/02 §3) — the web UI's change token.
    /// Reads it from a fresh snapshot.
    pub fn commit_seq(&self) -> Result<u64> {
        self.engine.with_read(|txn| graph::read_commit_seq(txn))
    }

    /// The error from the native engine's most recent post-commit
    /// maintenance pass (memtable flush / compaction), if that pass failed —
    /// `None` when the last pass succeeded or the backend has no such pass.
    ///
    /// A commit whose batch is durable returns `Ok` even when the maintenance
    /// it triggers fails (arch/01 §3: the write landed; the WAL and memtable
    /// just stay larger than intended until the next commit retries), so a
    /// disk that keeps taking the log but refuses new files is invisible to
    /// writers. This is where it becomes visible: `drsg check` / `drsg
    /// stats` print it and the dashboard's `db.stats` carries it, so a
    /// persistently failing flush is an operator's problem rather than a log
    /// line nobody reads.
    pub fn last_maintenance_error(&self) -> Option<String> {
        match &self.engine {
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => e.last_maintenance_error(),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// How many on-disk runs still carry the storage format that has no block
    /// checksums — `0` on a fully upgraded store, and on every other backend.
    ///
    /// A compaction rewrites what it merges, so a store written to often
    /// upgrades itself; one that settles below the compaction threshold never
    /// does. Reported by `drsg check` so the gap is visible rather than a
    /// matter of how busy the store happened to be.
    pub fn legacy_runs(&self) -> usize {
        match &self.engine {
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => e.legacy_runs(),
            #[allow(unreachable_patterns)]
            _ => 0,
        }
    }

    /// Rewrite every run still in the old format, so its blocks gain the
    /// checksum that makes a bit-rotted read an error instead of a wrong
    /// answer. Returns how many runs were rewritten.
    ///
    /// The entries are re-encoded as they stand: nothing is garbage-collected
    /// and no version becomes unreachable, so an upgraded store holds exactly
    /// what it held. It takes the writer slot for the pass, and is safe to
    /// interrupt — each run is replaced before the next is read, so a crash
    /// leaves a prefix upgraded and the rest for next time. A no-op on the
    /// other backends.
    pub fn upgrade_storage(&self) -> Result<usize> {
        match &self.engine {
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => e.upgrade_runs(),
            #[allow(unreachable_patterns)]
            _ => Ok(0),
        }
    }

    /// Records a query that ran, so it can be run again — the dashboard's
    /// history list and the CLI's `history`.
    ///
    /// `keep` caps the list: the oldest are purged as new ones arrive, which is
    /// what makes it a history rather than a log. Running the same query twice
    /// in a row restamps the entry it already has instead of adding a second —
    /// see [`graph::record_query`]. Returns the id it was filed under.
    ///
    /// A **write**, and callers should treat it as best-effort: a query that
    /// ran is a query that ran, whether or not the note about it landed.
    ///
    /// Not a *graph* write, though: it leaves [`commit_seq`](Self::commit_seq)
    /// alone. That sequence is the graph cache's version stamp (arch/02 §3),
    /// and advancing it for a history row would flush the whole cache after
    /// every query — the cache would never be warm for the second of two
    /// queries in a row. Nothing a graph read returns changes here, so the
    /// stamp stays and so does the cache.
    pub fn record_query(&self, plane: &str, query: &str, keep: usize) -> Result<u64> {
        let at = now_millis();
        self.engine
            .with_write_unstamped(|txn| graph::record_query(txn, plane, query, at, keep))
    }

    /// The queries recorded, newest first, at most `limit` of them.
    pub fn query_history(&self, limit: usize) -> Result<Vec<QueryRecord>> {
        self.engine.with_read(|txn| graph::list_history(txn, limit))
    }

    /// One recorded query, by id; `None` when it has been purged or never was.
    pub fn recorded_query(&self, id: u64) -> Result<Option<QueryRecord>> {
        self.engine.with_read(|txn| graph::get_history(txn, id))
    }

    /// How many queries a history keeps unless a caller says otherwise. Two
    /// hundred is a few days of a person's work and a few seconds of an
    /// agent's, which is the right side of both.
    pub const DEFAULT_HISTORY: usize = 200;

    /// Register a commit-time change observer (ROADMAP §5): after every
    /// committed write, `f` is called with the [`ChangeSet`] that landed. Only
    /// one observer at a time — a second call replaces the first. The callback
    /// runs synchronously on the committing thread, so keep it cheap (the web
    /// layer just forwards into a broadcast channel). Node/edge data changes are
    /// reported; plane/schema/index-declaration writes are not.
    pub fn on_change(&self, f: impl Fn(ChangeSet) + Send + Sync + 'static) {
        *self
            .change_observer
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(f));
    }

    fn has_change_observer(&self) -> bool {
        self.change_observer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn notify_change(&self, changes: ChangeSet) {
        let observer = self
            .change_observer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(observer) = observer {
            observer(changes);
        }
    }

    /// The retained history window as commit sequences: `(oldest queryable,
    /// latest)` — the inclusive range [`AsOf::Seq`] can address. Native-only
    /// (time-travel needs the LSM engine's versioning).
    #[cfg(feature = "native-backend")]
    pub fn history(&self) -> Result<(u64, u64)> {
        let (floor, latest) = self.engine.snapshot_window()?;
        let oldest = self
            .engine
            .with_read_at(floor, |txn| graph::read_commit_seq(txn))?;
        let newest = self
            .engine
            .with_read_at(latest, |txn| graph::read_commit_seq(txn))?;
        Ok((oldest, newest))
    }

    /// Bound how far back time-travel can reach: keep the last `keep_commits`
    /// commits queryable (`None` ⇒ unbounded, the default). Takes effect at the
    /// next compaction and never resurrects versions an earlier compaction
    /// already reclaimed. A no-op on a memory database (no history to bound).
    #[cfg(feature = "native-backend")]
    pub fn set_retention(&self, keep_commits: Option<u64>) {
        if let Engine::Native(e) = &self.engine {
            e.set_retention(keep_commits);
        }
    }

    /// Resolve a time-travel address ([`AsOf`]) to the storage snapshot to pin.
    /// Both `Seq` and `Time` use "at or before" semantics; a value beyond the
    /// latest commit clamps to it, one older than retained history errors.
    ///
    /// The graph commit sequence and commit time are both monotonic
    /// non-decreasing in the storage snapshot, so the target snapshot is the
    /// binary-search boundary over the retained window — O(log history) small
    /// meta reads, no per-commit index to maintain.
    #[cfg(feature = "native-backend")]
    fn resolve_as_of(&self, at: AsOf) -> Result<u64> {
        let (floor, latest) = self.engine.snapshot_window()?;
        match at {
            AsOf::Seq(target) => {
                self.search_at_or_before(floor, latest, target, "commit sequence", |snap| {
                    self.engine
                        .with_read_at(snap, |txn| graph::read_commit_seq(txn))
                })
            }
            AsOf::Time(target) => self.search_at_or_before(
                floor,
                latest,
                target,
                "timestamp",
                // A pre-time-index snapshot (no stamp) counts as "infinitely
                // old" so it never shadows a later, stamped commit.
                |snap| {
                    self.engine.with_read_at(snap, |txn| {
                        Ok(graph::read_commit_time(txn)?.unwrap_or(i64::MIN))
                    })
                },
            ),
        }
    }

    /// Largest snapshot in `[floor, latest]` whose `probe` value is `<= target`
    /// (the value is monotonic non-decreasing in the snapshot). Errors if even
    /// `floor` is already past `target` — the point predates retained history.
    #[cfg(feature = "native-backend")]
    fn search_at_or_before<V: Ord + Copy>(
        &self,
        floor: u64,
        latest: u64,
        target: V,
        kind: &str,
        probe: impl Fn(u64) -> Result<V>,
    ) -> Result<u64> {
        if probe(floor)? > target {
            return Err(Error::InvalidArgument(format!(
                "requested {kind} is older than the retained history \
                 (raise retention or pick a more recent point)"
            )));
        }
        let (mut lo, mut hi) = (floor, latest);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2); // upper mid ⇒ converge on the max
            if probe(mid)? <= target {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        Ok(lo)
    }

    /// Whether opening this database has anything to write: no meta yet
    /// (fresh), a format that is not the current one (bad magic and
    /// unsupported versions included — `graph::init` is left to report
    /// those from the write path), or a plane without a counters row. A
    /// `false` means `init` commits nothing.
    fn needs_bootstrap(txn: &dyn ReadTransaction) -> Result<bool> {
        use crate::storage::keys;
        if txn.get(TableId::Meta, keys::META_MAGIC)?.as_deref() != Some(keys::MAGIC) {
            return Ok(true);
        }
        let current = graph::FORMAT_VERSION.to_be_bytes();
        if txn
            .get(TableId::Meta, keys::META_FORMAT_VERSION)?
            .as_deref()
            != Some(&current[..])
        {
            return Ok(true);
        }
        for (plane, _name) in graph::list_planes(txn)? {
            if txn
                .get(TableId::Meta, &keys::counters_key(plane))?
                .is_none()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the counters rows may count a label named twice as two, as
    /// versions before [`META_COUNTERS_DISTINCT`] did: a node leaving such a
    /// row would take out one and leave one behind.
    ///
    /// [`META_COUNTERS_DISTINCT`]: crate::storage::keys::META_COUNTERS_DISTINCT
    fn needs_recount(txn: &dyn ReadTransaction) -> Result<bool> {
        let marker = crate::storage::keys::META_COUNTERS_DISTINCT;
        Ok(txn.get(TableId::Meta, marker)?.is_none())
    }

    /// Whether a vector-index event failed to apply after its commit was
    /// durable, leaving the in-memory HNSW registry behind the KV.
    pub(crate) fn indexes_diverged(&self) -> bool {
        self.indexes_diverged
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Record that the in-memory HNSW registry no longer mirrors the KV. From
    /// here the registry is served as-is (it is still the better answer than
    /// none) but never persisted: `save_sidecars` withholds the sidecar and
    /// `snapshot` embeds a fresh rebuild, so no later open can inherit the
    /// divergence.
    pub(crate) fn note_index_divergence(&self) {
        self.indexes_diverged
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn indexes(&self) -> std::sync::RwLockReadGuard<'_, VectorRegistry> {
        self.indexes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn indexes_mut(&self) -> std::sync::RwLockWriteGuard<'_, VectorRegistry> {
        self.indexes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn keywords(&self) -> std::sync::RwLockReadGuard<'_, KeywordRegistry> {
        self.keywords
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn keywords_mut(&self) -> std::sync::RwLockWriteGuard<'_, KeywordRegistry> {
        self.keywords
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Looks up an existing plane by name. The `"startup"` plane always exists.
    pub fn plane(&self, name: &str) -> Result<PlaneHandle<'_>> {
        let id = self
            .engine
            .with_read(|txn| graph::plane_id_by_name(txn, name))?
            .ok_or_else(|| Error::NotFound(format!("plane '{name}'")))?;
        Ok(PlaneHandle {
            db: self,
            id,
            #[cfg(feature = "native-backend")]
            as_of: None,
            deadline: None,
        })
    }

    /// Creates a new, empty plane (arch/09 §3). Errors with `PlaneExists`
    /// if the name is taken.
    pub fn create_plane(&self, name: &str, props: Properties) -> Result<PlaneHandle<'_>> {
        let id = self
            .engine
            .with_write(|txn| graph::create_plane(txn, name, &props))?;
        tracing::info!(name, id = id.0, "created plane");
        Ok(PlaneHandle {
            db: self,
            id,
            #[cfg(feature = "native-backend")]
            as_of: None,
            deadline: None,
        })
    }

    /// Deletes a plane and everything on it (arch/09 §3). Idempotent for an
    /// already-absent plane id. Errors with `InvalidArgument` for
    /// `PlaneId::STARTUP`, which always exists.
    pub fn drop_plane(&self, id: PlaneId) -> Result<()> {
        use crate::storage::keys;
        self.engine.with_write(|txn| {
            graph::drop_plane(txn, id)?;
            // The plane's `meta` rows live under their own prefixes, not the
            // plane key prefix the graph-level drop sweeps: the summary
            // counters and the vector/keyword index declarations. Left
            // behind, a declaration would resurrect an index on the next
            // open — rebuilt over nothing, forever — and an id that is never
            // reused would still be "indexed" in every catalog.
            txn.delete(TableId::Meta, &keys::counters_key(id))?;
            for decl in graph::list_vector_indexes(txn)? {
                if decl.plane == id {
                    txn.delete(
                        TableId::Meta,
                        &keys::vindex_decl_key(id, &decl.label, &decl.property),
                    )?;
                }
            }
            for (plane, label, property, _) in graph::list_keyword_indexes(txn)? {
                if plane == id {
                    txn.delete(TableId::Meta, &keys::kindex_decl_key(id, &label, &property))?;
                }
            }
            Ok(())
        })?;
        // The live registries mirror the declarations; plane ids are never
        // reused, so a straggler could only waste memory and sidecar bytes.
        self.indexes_mut().drop_plane(id);
        self.keywords_mut().drop_plane(id);
        tracing::info!(id = id.0, "dropped plane");
        Ok(())
    }

    /// Every plane as `(id, name)`, ascending by id (arch/04 §1).
    pub fn planes(&self) -> Result<Vec<(PlaneId, String)>> {
        self.engine.with_read(|txn| graph::list_planes(txn))
    }

    /// Every plane's summary counters, rolled up (arch/03 §5): one row read
    /// per plane, where [`Database::catalog`] scans everything — this is the
    /// dashboard's call.
    pub fn counters(&self) -> Result<PlaneCounters> {
        self.engine.with_read(|txn| {
            let mut rollup = PlaneCounters::default();
            for (plane, _name) in graph::list_planes(txn)? {
                let one =
                    match txn.get(TableId::Meta, &crate::storage::keys::counters_key(plane))? {
                        Some(bytes) => PlaneCounters::decode(&bytes)?,
                        None => catalog::count(txn, plane)?,
                    };
                rollup.merge(&one);
            }
            Ok(rollup)
        })
    }

    /// The soft-schema catalog rolled up across every plane (arch/03 §5).
    pub fn catalog(&self) -> Result<CatalogSnapshot> {
        self.engine.with_read(|txn| {
            let mut rollup = CatalogSnapshot::default();
            for (plane, _name) in graph::list_planes(txn)? {
                rollup.merge(&catalog::compute(txn, plane)?);
            }
            Ok(rollup)
        })
    }
}

/// Scope handle for one plane — all data access goes through one of these
/// (arch/09 §4). Copy-cheap, borrows the database.
#[derive(Clone, Copy)]
pub struct PlaneHandle<'db> {
    db: &'db Database,
    id: PlaneId,
    /// When set, every read on this handle is pinned to this past storage
    /// snapshot (time-travel / AS OF, ROADMAP §4) instead of the latest commit.
    /// Reads only — writes always target the current state. `None` ⇒ live.
    /// Gated to the native backend, the only one that can be time-travelled.
    #[cfg(feature = "native-backend")]
    as_of: Option<u64>,
    /// When set, a query started from this handle stops with `Timeout` once
    /// this instant passes. `None` ⇒ run to completion, which is right for an
    /// embedded caller running its own query and wrong for a server running
    /// someone else's.
    deadline: Option<std::time::Instant>,
}

impl std::fmt::Debug for PlaneHandle<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaneHandle").field("id", &self.id).finish()
    }
}

impl<'db> PlaneHandle<'db> {
    pub fn id(&self) -> PlaneId {
        self.id
    }

    /// Returns a handle whose reads observe the graph **as of** a past point
    /// (time-travel / AS OF, ROADMAP §4) — every query, traversal, algorithm,
    /// and lookup made through it sees the state at that commit. Read-only:
    /// writes on the returned handle still target the current state.
    ///
    /// Native backend only (hence gated to it); errors if the point is older
    /// than the retained history. A point beyond the latest commit clamps to
    /// the latest (i.e. "now").
    ///
    /// Index-backed terminals are answered from the snapshot, not the live
    /// indexes: vector searches brute-force the pinned records (exact,
    /// unindexed) and keyword searches compute BM25 from the pinned records
    /// the same way (one label scan and analysis per query). A historical
    /// keyword or hybrid result is therefore the snapshot's own answer —
    /// the nodes that matched *then*, on the text they held then, scored
    /// against that corpus — not a filter over today's index.
    #[cfg(feature = "native-backend")]
    pub fn as_of(mut self, at: AsOf) -> Result<Self> {
        self.as_of = Some(self.db.resolve_as_of(at)?);
        Ok(self)
    }

    /// The snapshot this handle reads at, if it is time-travelling.
    #[cfg(feature = "native-backend")]
    pub fn as_of_snapshot(&self) -> Option<u64> {
        self.as_of
    }

    /// Stop queries started from this handle once `deadline` passes, with
    /// [`Error::Timeout`].
    ///
    /// Cooperative and row-paced: it bounds work that flows through the
    /// pipeline. It does not interrupt a single storage call already in
    /// progress, nor the graph algorithms, which do not produce rows as they
    /// run — see [`crate::compute::exec`].
    ///
    /// Servers should set this per request. An embedded caller generally
    /// should not: it is running its own query, and cutting it off part-way
    /// would be a worse answer than a slow one.
    pub fn with_deadline(mut self, deadline: std::time::Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Run `f` over a read txn — pinned to this handle's `as_of` snapshot when
    /// time-travelling, else the latest committed snapshot. The single seam
    /// every read on this handle flows through, so AS OF applies uniformly.
    /// On non-native builds there is no `as_of`, so it is always the latest.
    fn with_read<T>(&self, f: impl FnOnce(&dyn ReadTransaction) -> Result<T>) -> Result<T> {
        #[cfg(feature = "native-backend")]
        if let Some(snapshot) = self.as_of {
            return self.db.engine.with_read_at(snapshot, f);
        }
        self.db.engine.with_read(f)
    }

    /// Like [`with_read`](Self::with_read) but hands `f` a full
    /// [`CachedReader`] (vector registry + the cross-query cache stamped with
    /// this snapshot's commit seq). The query/algorithm/hybrid terminals use it.
    fn with_reader<T>(&self, f: impl FnOnce(&CachedReader) -> Result<T>) -> Result<T> {
        let registry = self.db.indexes();
        // The BM25 registry rides along too, so a plan's keyword/hybrid source
        // can search it through the same reader (no second lock inside exec).
        let keywords = self.db.keywords();
        let cache = &self.db.cache;
        // A time-travelling read drops the live vector index (built from the
        // latest commit, so it can't answer a past snapshot); its vector
        // searches then brute-force the pinned snapshot — correct, unindexed.
        // BM25 has no unindexed path, so its keyword searches filter the live
        // postings through the snapshot instead (see `CachedReader`).
        #[cfg(feature = "native-backend")]
        let historical = self.as_of.is_some();
        #[cfg(not(feature = "native-backend"))]
        let historical = false;
        // Captured before the snapshot opens, on purpose: a restore or
        // replicated batch that lands while this read is open reuses a seq
        // the read may already be stamping entries with, and the L2 tells
        // the two apart only by this token (arch/02 §3).
        let generation = cache.generation();
        self.with_read(|txn| {
            // The snapshot's own commit seq stamps the cache — for a historical
            // read that is the past seq, so the exact-seq cache never serves
            // "latest" records to a time-travelling query.
            let seq = graph::read_commit_seq(txn)?;
            let reader = if historical {
                CachedReader::with_cache_historical(txn, self.id, cache, seq, generation)
            } else {
                CachedReader::with_cache(txn, self.id, &registry, cache, seq, generation)
            }
            .with_keywords(&keywords);
            f(&reader)
        })
    }

    /// This plane's name.
    pub fn name(&self) -> Result<String> {
        self.read_plane().map(|(name, _)| name)
    }

    /// This plane's own property map (arch/09 §2) — provenance, description,
    /// etc. (Not the graph data; that's `node`/`query`.)
    pub fn properties(&self) -> Result<Properties> {
        self.read_plane().map(|(_, props)| props)
    }

    fn read_plane(&self) -> Result<(String, Properties)> {
        self.with_read(|txn| graph::read_plane(txn, self.id))?
            .ok_or_else(|| Error::NotFound(format!("plane {}", self.id.0)))
    }

    /// Replaces this plane's property map (arch/09 §3).
    pub fn set_properties(&self, props: Properties) -> Result<()> {
        self.db
            .engine
            .with_write(|txn| graph::set_plane_properties(txn, self.id, &props))
    }

    /// Edits this plane's property map in place, under the one write lock:
    /// `f` sees the map as it is at write time and what it leaves is what is
    /// stored. The way to add or replace *one* property — `properties()`
    /// followed by `set_properties()` reads under one transaction and writes
    /// under another, and a writer in between (a sync point stamped while an
    /// ingest ledger is being recorded) is overwritten with the stale map.
    pub fn update_properties(&self, f: impl FnOnce(&mut Properties)) -> Result<()> {
        self.db.engine.with_write(|txn| {
            let (_, mut props) = graph::read_plane(txn, self.id)?
                .ok_or_else(|| Error::NotFound(format!("plane {}", self.id.0)))?;
            f(&mut props);
            graph::set_plane_properties(txn, self.id, &props)
        })
    }

    /// Renames this plane (arch/09 §3); the handle's id is unchanged, so it
    /// stays valid. Errors if the name is taken or this is the startup plane.
    pub fn rename(&self, new_name: &str) -> Result<()> {
        self.db
            .engine
            .with_write(|txn| graph::rename_plane(txn, self.id, new_name))
    }

    /// Fetches one node with decoded labels and properties; `None` if the id
    /// does not exist in this plane.
    pub fn node(&self, id: NodeId) -> Result<Option<NodeRecord>> {
        self.with_read(|txn| self.unexpired(txn, graph::get_node(txn, self.id, id)?))
    }

    /// Fetches the node bound to a caller-supplied external key (arch/01 §2);
    /// `None` if no node in this plane carries that key.
    pub fn node_by_key(&self, external_key: &str) -> Result<Option<NodeRecord>> {
        self.with_read(|txn| {
            let found = graph::get_node_by_external_key(txn, self.id, external_key)?;
            self.unexpired(txn, found)
        })
    }

    /// Drops a record whose [`EXPIRES_AT`] has passed, so these direct reads
    /// hide exactly what a query would (`api::cache::Expiry`). The clock is
    /// read per call here — each is its own read, with no plan to stay
    /// consistent across.
    fn unexpired(
        &self,
        txn: &dyn ReadTransaction,
        found: Option<NodeRecord>,
    ) -> Result<Option<NodeRecord>> {
        match found {
            Some(n) if graph::expiry_used(txn, self.id)? && n.expired_at(now_millis()) => Ok(None),
            other => Ok(other),
        }
    }

    /// 1-hop expansion, dropping any neighbour whose node has expired.
    fn unexpired_neighbors(
        &self,
        txn: &dyn ReadTransaction,
        all: Vec<Neighbor>,
    ) -> Result<Vec<Neighbor>> {
        if !graph::expiry_used(txn, self.id)? {
            return Ok(all);
        }
        let now = now_millis();
        let mut live = Vec::with_capacity(all.len());
        for n in all {
            if graph::get_node(txn, self.id, n.node)?.is_some_and(|rec| !rec.expired_at(now)) {
                live.push(n);
            }
        }
        Ok(live)
    }

    /// Fetches one edge with its resolved type name and properties; `None`
    /// if the id does not exist in this plane.
    pub fn edge(&self, id: EdgeId) -> Result<Option<EdgeRecord>> {
        self.with_read(|txn| graph::get_edge(txn, self.id, id))
    }

    /// 1-hop expansion; `ty = None` means any edge type.
    pub fn neighbors(&self, id: NodeId, dir: Dir, ty: Option<&str>) -> Result<Vec<Neighbor>> {
        self.with_read(|txn| {
            let all = graph::neighbors(txn, self.id, id, dir, ty)?;
            self.unexpired_neighbors(txn, all)
        })
    }

    /// This plane's soft-schema catalog (arch/03 §5) — the descriptive shape
    /// (labels, property types/descriptions, edge-type connectivity, counts)
    /// the MCP layer serves as "schema". Computed by scanning the plane.
    pub fn catalog(&self) -> Result<CatalogSnapshot> {
        self.with_read(|txn| catalog::compute(txn, self.id))
    }

    /// The plane's summary counters (arch/03 §5): one row read, maintained
    /// transactionally with every mutation — the dashboard's numbers in
    /// constant time. A snapshot from before the row existed (an old
    /// database, a deep `AS OF`) falls back to counting the plane at that
    /// snapshot.
    pub fn counters(&self) -> Result<PlaneCounters> {
        let id = self.id;
        self.with_read(|txn| {
            match txn.get(TableId::Meta, &crate::storage::keys::counters_key(id))? {
                Some(bytes) => PlaneCounters::decode(&bytes),
                None => catalog::count(txn, id),
            }
        })
    }

    /// Starts a query in this plane (arch/03, arch/04 §3). Defaults to
    /// scanning every node; call a source method (`scan_label`, `seek_ids`,
    /// …) to narrow it, then chain steps and a terminal:
    ///
    /// ```ignore
    /// let papers = plane.query()
    ///     .scan_label("Paper")
    ///     .expand_out("CITES")
    ///     .filter(p("year").ge(2020))
    ///     .limit(10)
    ///     .nodes()?;
    /// ```
    pub fn query(&self) -> QueryBuilder<'db> {
        QueryBuilder {
            plane: *self,
            plan: LogicalPlan::new(Source::ScanAll),
        }
    }

    /// A query from an already-built (e.g. deserialized) [`LogicalPlan`] —
    /// the entry point for running a plan received over the wire or from the
    /// CLI's `query` command. Terminals work as usual.
    pub fn query_from_plan(&self, plan: LogicalPlan) -> QueryBuilder<'db> {
        QueryBuilder { plane: *self, plan }
    }

    /// Starts a graph-algorithm run in this plane (ROADMAP §1). Whole-plane by
    /// default; scope to one label with [`AlgoBuilder::label`]. Each terminal
    /// runs over a single read snapshot and returns a transient, read-only
    /// result — no graph mutation:
    ///
    /// ```ignore
    /// let ranks = plane.algo().pagerank(Default::default())?;   // [(id, score)]
    /// let (comp, n) = plane.algo().label("Doc").connected_components()?;
    /// let path = plane.algo().shortest_path(a, b, &Default::default())?;
    /// ```
    pub fn algo(&self) -> AlgoBuilder<'db> {
        AlgoBuilder {
            plane: *self,
            label: None,
        }
    }

    /// Starts a hybrid retrieval query (ROADMAP §2): fuse vector similarity,
    /// BM25 keyword, and graph-proximity channels into one ranking. Add the
    /// channels you want, then `run`:
    ///
    /// ```ignore
    /// let hits = plane.hybrid()
    ///     .label("Doc")
    ///     .vector("emb", query_vec, Metric::Cosine)   // caller pre-embeds the text
    ///     .keyword("body", "graph databases")
    ///     .graph(2, 0.5)                               // proximity boost, 2 hops
    ///     .k(10)
    ///     .run()?;
    /// ```
    pub fn hybrid(&self) -> HybridBuilder<'db> {
        HybridBuilder {
            plane: *self,
            spec: HybridSpec {
                label: None,
                vector: None,
                keyword: None,
                graph: None,
                weights: HybridWeights::default(),
                candidates: 100,
                k: 10,
            },
        }
    }

    /// Declares (and builds) a vector index on `(label, property)` with
    /// `metric` (arch/01 §5). Idempotent; errors if an index already exists
    /// on the same pair with a different metric. Existing matching nodes are
    /// indexed immediately, and later writes keep it coherent.
    ///
    /// The width is left to the first vector written. Name it with
    /// [`Self::ensure_vector_index_of_width`] to have every write held to it
    /// from the start, including the first.
    pub fn ensure_vector_index(&self, label: &str, property: &str, metric: Metric) -> Result<()> {
        self.declare_vector_index(label, property, metric, None)
    }

    /// [`Self::ensure_vector_index`], declaring the width every vector in the
    /// index must be (#123).
    ///
    /// A write of any other width is refused from then on, so a caller that
    /// knows its model's width can say so before the first embedding arrives
    /// — the one case an index cannot work out for itself, because the first
    /// vector written is what it would otherwise believe.
    pub fn ensure_vector_index_of_width(
        &self,
        label: &str,
        property: &str,
        metric: Metric,
        dim: usize,
    ) -> Result<()> {
        self.declare_vector_index(label, property, metric, Some(dim))
    }

    fn declare_vector_index(
        &self,
        label: &str,
        property: &str,
        metric: Metric,
        dim: Option<usize>,
    ) -> Result<()> {
        let plane = self.id;
        if let Some(dim) = dim {
            let held = self
                .db
                .engine
                .with_read(|txn| crate::index::stored_width(txn, plane, label, property))?;
            refuse_width_against_store(held, dim, label, property)?;
        }
        self.db.engine.with_write(|txn| {
            graph::declare_vector_index(txn, plane, label, property, metric, dim).map(|_| ())
        })?;
        // Build the in-memory index from committed data. The declaration is
        // read back rather than passed through, so the entry carries the width
        // the store now holds — which is the one already declared when this
        // call named none.
        self.db.engine.with_read(|txn| {
            let decl = graph::list_vector_indexes(txn)?
                .into_iter()
                .find(|d| d.plane == plane && d.label == label && d.property == property)
                .ok_or_else(|| {
                    Error::Corrupt(format!(
                        "the vector index just declared on {label}.{property} is not there"
                    ))
                })?;
            self.db.indexes_mut().build_entry(txn, &decl)
        })
    }

    /// Declares (and builds) a BM25 keyword index on `(label, property)` with
    /// `language` (ROADMAP §2). Idempotent; errors if one already exists on the
    /// same pair with a different language. Existing string values are indexed
    /// immediately, and later writes keep it coherent.
    pub fn ensure_keyword_index(
        &self,
        label: &str,
        property: &str,
        language: Language,
    ) -> Result<()> {
        let plane = self.id;
        self.db.engine.with_write(|txn| {
            graph::declare_keyword_index(txn, plane, label, property, language).map(|_| ())
        })?;
        self.db.engine.with_read(|txn| {
            self.db
                .keywords_mut()
                .build_entry(txn, plane, label, property, language)
        })
    }

    /// BM25 keyword search over a declared index (ROADMAP §2), most-relevant
    /// first. Empty if no keyword index is declared on `(label, property)`.
    pub fn keyword_search(
        &self,
        label: &str,
        property: &str,
        query: &str,
        k: usize,
    ) -> Vec<(NodeId, f32)> {
        // Through the query reader rather than the registry directly, so the
        // hits are this handle's snapshot's: filtered through it on a live
        // read, computed from it under AS OF (arch/04 §3).
        self.with_reader(|reader| reader.keyword_search(label, property, query, k))
            .unwrap_or_default()
    }

    /// The vector indexes declared on this plane, as `(label, property,
    /// metric)` — what a hybrid/vector search can accelerate against.
    pub fn vector_indexes(&self) -> Vec<(String, String, Metric)> {
        self.db.indexes().declared(self.id)
    }

    /// [`Self::vector_indexes`] with each index's vector width, so a caller can
    /// compare its own embeddings against what is indexed instead of inferring
    /// it from an empty answer.
    pub fn vector_index_widths(&self) -> Vec<VectorIndexInfo> {
        self.db.indexes().declared_widths(self.id)
    }

    /// The width of one declared vector index, or `None` when `(label,
    /// property)` has no index — in which case a search still answers, from
    /// the exact fallback, and no width is knowable in advance.
    pub fn vector_index_width(&self, label: &str, property: &str) -> Option<IndexWidth> {
        self.db.indexes().width(self.id, label, property)
    }

    /// The keyword indexes declared on this plane, as `(label, property,
    /// language)` — the BM25 channel can only search these.
    pub fn keyword_indexes(&self) -> Vec<(String, String, Language)> {
        self.db.keywords().declared(self.id)
    }

    /// Starts a write transaction scoped to this plane. Blocks while another
    /// write transaction is open (single writer, arch/01 §6).
    pub fn write(&self) -> Result<WriteTxn<'db>> {
        let inner = match &self.db.engine {
            Engine::Memory(e) => TxnInner::Memory(Box::new(e.begin_write()?)),
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            Engine::Redb(e) => TxnInner::Redb(Box::new(e.begin_write()?)),
            #[cfg(feature = "native-backend")]
            Engine::Native(e) => TxnInner::Native(Box::new(e.begin_write()?)),
        };
        // Snapshot this plane's declared indexes so mutations can mirror into
        // them at commit without re-locking per operation.
        let decls = self.vector_index_widths();
        let kw_decls = self.db.keywords().declared(self.id);
        Ok(WriteTxn {
            db: self.db,
            plane: self.id,
            inner,
            ids: IdAllocator::new(),
            decls,
            events: Vec::new(),
            kw_decls,
            kw_events: Vec::new(),
            changes: ChangeBuffer::default(),
            counters: CounterDelta::default(),
        })
    }
}

// Both variants boxed: whichever backend txn is larger, the enum stays two
// pointers wide, and a write transaction allocates once per begin_write.
enum TxnInner<'db> {
    Memory(Box<MemoryWriteTxn<'db>>),
    #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
    Redb(Box<RedbWriteTxn>),
    #[cfg(feature = "native-backend")]
    Native(Box<NativeWriteTxn<'db>>),
}

/// A vector-index coherence event, buffered during a write and applied to the
/// registry at commit (never on abort — mirroring the KV's own semantics).
enum IndexEvent {
    Upsert {
        label: String,
        property: String,
        node: NodeId,
        vector: Vec<f32>,
    },
    Remove {
        label: String,
        property: String,
        node: NodeId,
    },
    RemoveNode(NodeId),
}

/// A keyword-index coherence event (ROADMAP §2) — the BM25 counterpart to
/// [`IndexEvent`], carrying the property *text* instead of a vector.
enum KwEvent {
    Upsert {
        label: String,
        property: String,
        node: NodeId,
        text: String,
    },
    Remove {
        label: String,
        property: String,
        node: NodeId,
    },
    RemoveNode(NodeId),
}

/// A plane-scoped write transaction. Dropped without [`commit`](Self::commit)
/// ⇒ all changes discarded.
/// Signed changes to a plane's [`PlaneCounters`], accumulated per write
/// transaction and folded into the stored row exactly once at commit — so a
/// thousand-node bulk load costs one row read and one row write, not a
/// thousand.
#[derive(Default)]
struct CounterDelta {
    nodes: i64,
    edges: i64,
    labels: BTreeMap<String, i64>,
    edge_types: BTreeMap<String, i64>,
}

impl CounterDelta {
    fn is_empty(&self) -> bool {
        self.nodes == 0
            && self.edges == 0
            && self.labels.values().all(|v| *v == 0)
            && self.edge_types.values().all(|v| *v == 0)
    }

    fn node_added(&mut self, labels: &[impl AsRef<str>]) {
        self.nodes += 1;
        for l in graph::distinct(labels) {
            *self.labels.entry(l.to_string()).or_default() += 1;
        }
    }

    fn node_removed(&mut self, labels: &[String]) {
        self.nodes -= 1;
        for l in graph::distinct(labels) {
            *self.labels.entry(l.to_string()).or_default() -= 1;
        }
    }

    fn edge_added(&mut self, ty: &str) {
        self.edges += 1;
        *self.edge_types.entry(ty.to_string()).or_default() += 1;
    }

    fn edge_removed(&mut self, ty: &str) {
        self.edges -= 1;
        *self.edge_types.entry(ty.to_string()).or_default() -= 1;
    }

    /// Folds this delta into `stored`, saturating at zero: a counter can
    /// only go negative through corruption, and clamping beats poisoning
    /// the row forever.
    fn apply(self, stored: &mut PlaneCounters) {
        fn shift(v: &mut u64, d: i64) {
            *v = v.saturating_add_signed(d);
        }
        shift(&mut stored.nodes, self.nodes);
        shift(&mut stored.edges, self.edges);
        for (k, d) in self.labels {
            let e = stored.labels.entry(k).or_default();
            shift(e, d);
        }
        for (k, d) in self.edge_types {
            let e = stored.edge_types.entry(k).or_default();
            shift(e, d);
        }
        stored.labels.retain(|_, v| *v > 0);
        stored.edge_types.retain(|_, v| *v > 0);
    }
}

pub struct WriteTxn<'db> {
    db: &'db Database,
    plane: PlaneId,
    inner: TxnInner<'db>,
    /// Batched node/edge id allocator (arch/01 §2 TODO) — see
    /// `graph::IdAllocator` for the abort/commit-safety argument.
    ids: IdAllocator,
    /// This plane's declared vector indexes, snapshotted at `write()` (see
    /// `record_node_events`).
    decls: Vec<VectorIndexInfo>,
    /// Buffered vector-index coherence events, applied at commit.
    events: Vec<IndexEvent>,
    /// This plane's declared keyword indexes, snapshotted at `write()`.
    kw_decls: Vec<(String, String, Language)>,
    /// Buffered keyword-index coherence events, applied at commit.
    kw_events: Vec<KwEvent>,
    /// Node/edge mutations this txn made, in order (ROADMAP §5 change feed),
    /// capped at [`CHANGE_DETAIL_CAP`] entities. Collapsed per entity and
    /// resolved to full records at commit — only when a change observer is
    /// registered, so it's free otherwise.
    changes: ChangeBuffer,
    /// Running counter changes, folded into the plane's stored
    /// [`PlaneCounters`] row at commit (arch/03 §5).
    counters: CounterDelta,
}

impl WriteTxn<'_> {
    fn txn(&mut self) -> &mut dyn WriteTransaction {
        match &mut self.inner {
            TxnInner::Memory(t) => &mut **t,
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            TxnInner::Redb(t) => &mut **t,
            #[cfg(feature = "native-backend")]
            TxnInner::Native(t) => &mut **t,
        }
    }

    /// Splits `self` into disjoint `(txn, ids)` borrows — needed by callers
    /// that both allocate an id and write with it in the same statement.
    /// A plain `self.ids.next_node_id(self.txn())` doesn't borrow-check:
    /// `self.txn()` takes `&mut self` as a method call, which the compiler
    /// can't see is disjoint from `self.ids` the way a direct field-pattern
    /// destructure can.
    fn txn_and_ids(&mut self) -> (&mut dyn WriteTransaction, &mut IdAllocator) {
        let WriteTxn { inner, ids, .. } = self;
        let txn: &mut dyn WriteTransaction = match inner {
            TxnInner::Memory(t) => &mut **t,
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            TxnInner::Redb(t) => &mut **t,
            #[cfg(feature = "native-backend")]
            TxnInner::Native(t) => &mut **t,
        };
        (txn, ids)
    }

    /// Buffers index events for a node given its labels and property map: an
    /// `Upsert` where a declared index's property is present as a vector, a
    /// `Remove` where it is absent or non-vector. No-op unless some index is
    /// declared for one of the node's labels.
    fn record_node_events(&mut self, node: NodeId, labels: &[&str], props: &Properties) {
        for i in &self.decls {
            let (label, property) = (&i.label, &i.property);
            if !labels.iter().any(|l| *l == label) {
                continue;
            }
            match props.get(property).map(|p| &p.value) {
                Some(PropValue::Vector(v)) => self.events.push(IndexEvent::Upsert {
                    label: label.clone(),
                    property: property.clone(),
                    node,
                    vector: v.clone(),
                }),
                _ => self.events.push(IndexEvent::Remove {
                    label: label.clone(),
                    property: property.clone(),
                    node,
                }),
            }
        }
    }

    /// Promotes a bare numeric array to [`PropValue::Vector`] wherever a
    /// declared vector index names that property on one of `labels`, and
    /// refuses a vector whose width that index contradicts
    /// ([`VectorIndexInfo::accept`]).
    ///
    /// A client that sends `[0.1, 0.2]` for an indexed property means an
    /// embedding; stored as a list it is indexed as nothing, and every search
    /// over it answers empty with no error to say why. Properties no index
    /// names are left exactly as given — the soft schema does not otherwise
    /// guess at a list's meaning.
    ///
    /// Each accepted width folds into `decls`, this transaction's own snapshot,
    /// so one write is internally consistent: the first vector of a batch sets
    /// the width the rest of the batch is held to, rather than five hundred
    /// nodes at two widths all landing and leaving the index mixed.
    fn coerce_declared_vectors(&mut self, labels: &[&str], props: &mut Properties) -> Result<()> {
        for i in &mut self.decls {
            if !labels.iter().any(|l| i.label == *l) {
                continue;
            }
            let Some(desc) = props.get_mut(&i.property) else {
                continue;
            };
            if let Some(v) = as_embedding(&desc.value, i.required_width()) {
                desc.value = PropValue::Vector(v);
            }
            if let PropValue::Vector(v) = &desc.value {
                i.accept(v.len())?;
            }
        }
        Ok(())
    }

    /// [`Self::coerce_declared_vectors`] for a single property, whose node's
    /// labels have to be read to know whether an index names it. Reads
    /// nothing unless some index names the property and the value is a vector
    /// already or a numeric array that may become one.
    fn coerced_prop(&mut self, id: NodeId, key: &str, mut prop: PropDesc) -> Result<PropDesc> {
        let indexable =
            matches!(prop.value, PropValue::Vector(_)) || numeric_array(&prop.value).is_some();
        if !indexable || !self.decls.iter().any(|i| i.property == key) {
            return Ok(prop);
        }
        let plane = self.plane;
        let Some(node) = graph::get_node(self.txn(), plane, id)? else {
            return Ok(prop);
        };
        for i in &mut self.decls {
            if i.property != key || !node.labels.contains(&i.label) {
                continue;
            }
            if let Some(v) = as_embedding(&prop.value, i.required_width()) {
                prop.value = PropValue::Vector(v);
            }
            if let PropValue::Vector(v) = &prop.value {
                i.accept(v.len())?;
            }
        }
        Ok(prop)
    }

    /// Notes on the plane that a node carrying [`EXPIRES_AT`] has been
    /// written, so reads know they must filter expired nodes (see
    /// `keys::expiry_key`). One meta write, and only when such a property is
    /// actually present.
    fn note_expiry(&mut self, props: &Properties) -> Result<()> {
        if props.contains_key(EXPIRES_AT) {
            let plane = self.plane;
            graph::mark_expiry_used(self.txn(), plane)?;
        }
        Ok(())
    }

    /// Note a node/edge mutation for the change feed (ROADMAP §5). Cheap — just
    /// buffers `(kind, id, op)`; the full record is resolved at commit, and only
    /// if a change observer is registered.
    fn record_change(&mut self, kind: ChangeKind, id: u64, op: ChangeOp) {
        self.changes.push(kind, id, op);
    }

    pub fn create_node(&mut self, labels: &[&str], mut props: Properties) -> Result<NodeId> {
        let plane = self.plane;
        self.coerce_declared_vectors(labels, &mut props)?;
        self.note_expiry(&props)?;
        let (txn, ids) = self.txn_and_ids();
        let id = ids.next_node_id(txn)?;
        graph::insert_node(txn, plane, id, None, labels, &props)?;
        self.counters.node_added(labels);
        self.record_node_events(id, labels, &props);
        self.record_kw_node_events(id, labels, &props);
        self.record_change(ChangeKind::Node, id.0, ChangeOp::Created);
        Ok(id)
    }

    /// Creates a node with a caller-supplied stable key, unique within the
    /// plane (arch/01 §2). Errors with `Conflict` if the key is already
    /// bound to a different node in this plane.
    pub fn create_node_with_key(
        &mut self,
        external_key: &str,
        labels: &[&str],
        mut props: Properties,
    ) -> Result<NodeId> {
        let plane = self.plane;
        self.coerce_declared_vectors(labels, &mut props)?;
        self.note_expiry(&props)?;
        let (txn, ids) = self.txn_and_ids();
        let id = ids.next_node_id(txn)?;
        graph::insert_node(txn, plane, id, Some(external_key), labels, &props)?;
        self.counters.node_added(labels);
        self.record_node_events(id, labels, &props);
        self.record_kw_node_events(id, labels, &props);
        self.record_change(ChangeKind::Node, id.0, ChangeOp::Created);
        Ok(id)
    }

    /// Creates a directed edge; both endpoints must exist in this plane
    /// (cross-plane edges are rejected — arch/09 §1).
    pub fn create_edge(
        &mut self,
        src: NodeId,
        dst: NodeId,
        ty: &str,
        props: Properties,
    ) -> Result<EdgeId> {
        let plane = self.plane;
        let (txn, ids) = self.txn_and_ids();
        let id = ids.next_edge_id(txn)?;
        graph::insert_edge(txn, plane, id, src, dst, ty, &props)?;
        self.counters.edge_added(ty);
        self.record_change(ChangeKind::Edge, id.0, ChangeOp::Created);
        Ok(id)
    }

    /// Bulk-loads `nodes` then `edges` into this plane in one pass — the fast
    /// path for initial ingest (arch/01 §2). Much faster than looping
    /// `create_node`/`create_edge`: one contiguous id reservation per kind,
    /// in-memory interning, and sorted batched writes with each table opened
    /// once.
    ///
    /// Edge endpoints are named by external key and must resolve within this
    /// batch or already exist in the plane. External keys must be fresh:
    /// duplicates are rejected both within the batch and against the plane's
    /// existing keys. [`WriteTxn::bulk_upsert`] is the same path for a batch
    /// that may overlap what is already there.
    pub fn bulk_load(
        &mut self,
        nodes: Vec<BulkNode<'_>>,
        edges: Vec<BulkEdge<'_>>,
    ) -> Result<BulkStats> {
        self.bulk_upsert(nodes, edges, OnConflict::Error)
    }

    /// Bulk-loads `nodes` then `edges`, deciding by `on_conflict` what to do
    /// with a node whose external key a live node already owns — so a batch
    /// that overlaps the plane can be ingested instead of refused.
    ///
    /// A kept node keeps its id, so edges already incident to it are
    /// untouched; the id reserved for the line that collided is simply never
    /// used. Under [`OnConflict::Update`] the incoming properties are written
    /// over the existing node's and the labels replace its own when the line
    /// carries any — absence is not a deletion, the soft schema's rule.
    pub fn bulk_upsert(
        &mut self,
        mut nodes: Vec<BulkNode<'_>>,
        edges: Vec<BulkEdge<'_>>,
        on_conflict: OnConflict,
    ) -> Result<BulkStats> {
        let plane = self.plane;
        if !self.decls.is_empty() {
            for node in &mut nodes {
                let labels = node.labels;
                self.coerce_declared_vectors(labels, &mut node.props)?;
            }
        }
        if nodes.iter().any(|n| n.props.contains_key(EXPIRES_AT)) {
            graph::mark_expiry_used(self.txn(), plane)?;
        }
        let stats = graph::bulk_load(self.txn(), plane, &nodes, &edges, on_conflict)?;

        // The merge runs here rather than in the loader because properties and
        // labels move index membership and the change feed, which `set_prop`
        // and `set_labels` already maintain and the KV layer cannot see.
        if on_conflict == OnConflict::Update {
            for &(i, id) in &stats.existing {
                for (key, prop) in nodes[i].props.clone() {
                    self.set_prop(id, &key, prop)?;
                }
                if !nodes[i].labels.is_empty() {
                    self.set_labels(id, nodes[i].labels)?;
                }
            }
        }

        // Built once: three loops below ask "was this position created?", and
        // a linear scan of `existing` inside each would be quadratic on a
        // batch that mostly collides — which is exactly the re-ingest case
        // this policy exists for.
        let kept: ahash::AHashSet<usize> = stats.existing.iter().map(|&(i, _)| i).collect();

        // Counters and the change feed count what was created. A kept node was
        // not added, and an updated one is recorded by `set_prop` itself.
        for (i, n) in nodes.iter().enumerate() {
            if !kept.contains(&i) {
                self.counters.node_added(n.labels);
            }
        }
        for e in &edges {
            self.counters.edge_added(e.ty);
        }

        // Change feed (ROADMAP §5): bulk-loaded nodes are creates. Edges are
        // omitted (bulk assigns their ids internally and the endpoints-by-key
        // path doesn't surface them); subscribers on a bulk ingest can
        // time-travel the seq for the edges. The buffer caps itself; past the
        // cap every further node is one overflow flag, so there is no point
        // walking the rest.
        //
        // Driven off the staged ids rather than a range from `node_start`:
        // once a conflict is kept, the reserved ids have holes in them and a
        // range would name ids that were never written.
        let created: Vec<u64> = stats
            .node_ids
            .iter()
            .enumerate()
            .filter(|(i, _)| !kept.contains(i))
            .map(|(_, id)| id.0)
            .collect();
        for id in created {
            if self.changes.overflowed {
                break;
            }
            self.record_change(ChangeKind::Node, id, ChangeOp::Created);
        }

        // Mirror bulk-loaded vectors into any declared in-memory index. Almost
        // always a no-op: bulk load precedes index declaration (which rebuilds
        // from the KV), so `decls` is empty here.
        if !self.decls.is_empty() {
            let mut new_events = Vec::new();
            // Created nodes only: a kept one either was not written at all
            // (`Skip`) or went through `set_prop`, which emits its own event.
            for (i, node) in nodes.iter().enumerate().filter(|(i, _)| !kept.contains(i)) {
                let node_id = stats.node_ids[i];
                for i in &self.decls {
                    let (label, property) = (&i.label, &i.property);
                    if node.labels.contains(&label.as_str())
                        && let Some(PropValue::Vector(v)) =
                            node.props.get(property).map(|p| &p.value)
                    {
                        new_events.push(IndexEvent::Upsert {
                            label: label.clone(),
                            property: property.clone(),
                            node: node_id,
                            vector: v.clone(),
                        });
                    }
                }
            }
            self.events.extend(new_events);
        }
        // Same for bulk-loaded text into any declared keyword index.
        if !self.kw_decls.is_empty() {
            let mut new_events = Vec::new();
            for (i, node) in nodes.iter().enumerate().filter(|(i, _)| !kept.contains(i)) {
                let node_id = stats.node_ids[i];
                for (label, property, _lang) in &self.kw_decls {
                    if node.labels.contains(&label.as_str())
                        && let Some(PropValue::Str(s)) = node.props.get(property).map(|p| &p.value)
                    {
                        new_events.push(KwEvent::Upsert {
                            label: label.clone(),
                            property: property.clone(),
                            node: node_id,
                            text: s.clone(),
                        });
                    }
                }
            }
            self.kw_events.extend(new_events);
        }
        Ok(stats)
    }

    /// Bulk-writes edges whose endpoints are already resolved node ids
    /// (arch/01 §2) — the id-based companion to [`bulk_load`](Self::bulk_load),
    /// used by `drsg import` which resolves and validates endpoints itself.
    /// **Trusted**: the caller must guarantee both endpoints exist; a bad id
    /// writes dangling adjacency.
    pub fn bulk_load_edges(&mut self, edges: Vec<BulkEdgeById<'_>>) -> Result<u64> {
        let plane = self.plane;
        let n = graph::bulk_load_edges(self.txn(), plane, &edges)?;
        for e in &edges {
            self.counters.edge_added(e.ty);
        }
        Ok(n)
    }

    /// Deletes a node, cascading to every incident edge in both directions
    /// (arch/01 §2). Idempotent: deleting an absent node is `Ok(())`.
    pub fn delete_node(&mut self, id: NodeId) -> Result<()> {
        let plane = self.plane;
        // The counters need what is about to go: the node's labels, and —
        // because deletion cascades — every incident edge's type.
        if let Some(node) = graph::get_node(self.txn(), plane, id)? {
            let mut incident: Vec<EdgeId> =
                graph::neighbors(self.txn(), plane, id, Dir::Both, None)?
                    .into_iter()
                    .map(|n| n.edge)
                    .collect();
            incident.sort_unstable();
            incident.dedup();
            for eid in incident {
                if let Some(edge) = graph::get_edge(self.txn(), plane, eid)? {
                    self.counters.edge_removed(&edge.ty);
                }
            }
            self.counters.node_removed(&node.labels);
        }
        graph::delete_node(self.txn(), plane, id)?;
        self.events.push(IndexEvent::RemoveNode(id));
        self.kw_events.push(KwEvent::RemoveNode(id));
        self.record_change(ChangeKind::Node, id.0, ChangeOp::Deleted);
        Ok(())
    }

    /// Deletes an edge and both of its adjacency entries. Idempotent.
    pub fn delete_edge(&mut self, id: EdgeId) -> Result<()> {
        let plane = self.plane;
        if let Some(edge) = graph::get_edge(self.txn(), plane, id)? {
            self.counters.edge_removed(&edge.ty);
        }
        graph::delete_edge(self.txn(), plane, id)?;
        self.record_change(ChangeKind::Edge, id.0, ChangeOp::Deleted);
        Ok(())
    }

    /// Sets (inserts or overwrites) one property on an existing node.
    /// Errors with `NotFound` if the node does not exist.
    pub fn set_prop(&mut self, id: NodeId, key: &str, prop: PropDesc) -> Result<()> {
        let plane = self.plane;
        let prop = self.coerced_prop(id, key, prop)?;
        if key == EXPIRES_AT {
            let plane = self.plane;
            graph::mark_expiry_used(self.txn(), plane)?;
        }
        let value = prop.value.clone();
        graph::set_node_prop(self.txn(), plane, id, key, prop)?;
        self.record_prop_event(id, key, Some(value.clone()))?;
        self.record_kw_prop_event(id, key, Some(value))?;
        self.record_change(ChangeKind::Node, id.0, ChangeOp::Updated);
        Ok(())
    }

    /// Removes one property from an existing node; removing an absent key
    /// is not an error (soft schema — arch/01 §4).
    pub fn remove_prop(&mut self, id: NodeId, key: &str) -> Result<()> {
        let plane = self.plane;
        graph::remove_node_prop(self.txn(), plane, id, key)?;
        self.record_prop_event(id, key, None)?;
        self.record_kw_prop_event(id, key, None)?;
        self.record_change(ChangeKind::Node, id.0, ChangeOp::Updated);
        Ok(())
    }

    /// Replaces a node's entire label set. Errors `NotFound` if the node is
    /// absent. Adjusts vector-index membership for any declared index whose
    /// label the node gained or lost.
    pub fn set_labels(&mut self, id: NodeId, labels: &[&str]) -> Result<()> {
        let plane = self.plane;
        // Snapshot the old labels + the node's props before the write so index
        // membership can be diffed (a node's spot in a `(label, property)` index
        // depends on whether it still carries that label).
        let node = graph::get_node(self.txn(), plane, id)?
            .ok_or_else(|| Error::NotFound(format!("node {}", id.0)))?;
        graph::set_node_labels(self.txn(), plane, id, labels)?;
        for old_label in graph::distinct(&node.labels) {
            *self
                .counters
                .labels
                .entry(old_label.to_string())
                .or_default() -= 1;
        }
        for new_label in graph::distinct(labels) {
            *self
                .counters
                .labels
                .entry(new_label.to_string())
                .or_default() += 1;
        }
        if !self.decls.is_empty() {
            self.record_labels_event(id, &node.labels, labels, &node.properties);
        }
        if !self.kw_decls.is_empty() {
            self.record_kw_labels_event(id, &node.labels, labels, &node.properties);
        }
        self.record_change(ChangeKind::Node, id.0, ChangeOp::Updated);
        Ok(())
    }

    /// Buffers index events for a label-set change: for each declared index the
    /// node newly matches (label gained + carries the vector) an `Upsert`, and
    /// for each it no longer matches (label lost) a `Remove`.
    fn record_labels_event(
        &mut self,
        node: NodeId,
        old: &[String],
        new: &[&str],
        props: &Properties,
    ) {
        let mut events = Vec::new();
        for i in &self.decls {
            let (label, property) = (&i.label, &i.property);
            let had = old.iter().any(|l| l == label);
            let has = new.iter().any(|l| l == label);
            if had == has {
                continue;
            }
            match props.get(property).map(|p| &p.value) {
                Some(PropValue::Vector(v)) if has => events.push(IndexEvent::Upsert {
                    label: label.clone(),
                    property: property.clone(),
                    node,
                    vector: v.clone(),
                }),
                Some(PropValue::Vector(_)) => events.push(IndexEvent::Remove {
                    label: label.clone(),
                    property: property.clone(),
                    node,
                }),
                _ => {} // no vector on this property ⇒ nothing indexed either way
            }
        }
        self.events.extend(events);
    }

    /// Buffers index events for a single-property change on `node`: an
    /// `Upsert` if the new value is a vector on an indexed `(label, key)`, a
    /// `Remove` otherwise. Cheap no-op unless some declared index names `key`.
    fn record_prop_event(
        &mut self,
        node: NodeId,
        key: &str,
        new_value: Option<PropValue>,
    ) -> Result<()> {
        if !self.decls.iter().any(|i| i.property == key) {
            return Ok(());
        }
        let plane = self.plane;
        let labels = match graph::get_node(self.txn(), plane, node)? {
            Some(n) => n.labels,
            None => return Ok(()), // node gone; nothing to mirror
        };
        let mut new_events = Vec::new();
        for i in &self.decls {
            let (label, property) = (&i.label, &i.property);
            if property == key && labels.iter().any(|l| l == label) {
                new_events.push(match &new_value {
                    Some(PropValue::Vector(v)) => IndexEvent::Upsert {
                        label: label.clone(),
                        property: property.clone(),
                        node,
                        vector: v.clone(),
                    },
                    _ => IndexEvent::Remove {
                        label: label.clone(),
                        property: property.clone(),
                        node,
                    },
                });
            }
        }
        self.events.extend(new_events);
        Ok(())
    }

    // ---- keyword-index mirrors (ROADMAP §2) ---------------------------------
    // The BM25 counterparts to the vector `record_*` helpers above: same
    // matching logic, but keyed off `kw_decls` and testing for a string value.

    /// Buffer keyword events for a new/replaced node: `Upsert` where a declared
    /// keyword index's property is present as a string, `Remove` otherwise.
    fn record_kw_node_events(&mut self, node: NodeId, labels: &[&str], props: &Properties) {
        for (label, property, _lang) in &self.kw_decls {
            if !labels.iter().any(|l| l == label) {
                continue;
            }
            match props.get(property).map(|p| &p.value) {
                Some(PropValue::Str(s)) => self.kw_events.push(KwEvent::Upsert {
                    label: label.clone(),
                    property: property.clone(),
                    node,
                    text: s.clone(),
                }),
                _ => self.kw_events.push(KwEvent::Remove {
                    label: label.clone(),
                    property: property.clone(),
                    node,
                }),
            }
        }
    }

    /// Buffer keyword events for a label-set change (gained/lost a declared
    /// index's label).
    fn record_kw_labels_event(
        &mut self,
        node: NodeId,
        old: &[String],
        new: &[&str],
        props: &Properties,
    ) {
        let mut events = Vec::new();
        for (label, property, _lang) in &self.kw_decls {
            let had = old.iter().any(|l| l == label);
            let has = new.iter().any(|l| l == label);
            if had == has {
                continue;
            }
            match props.get(property).map(|p| &p.value) {
                Some(PropValue::Str(s)) if has => events.push(KwEvent::Upsert {
                    label: label.clone(),
                    property: property.clone(),
                    node,
                    text: s.clone(),
                }),
                Some(PropValue::Str(_)) => events.push(KwEvent::Remove {
                    label: label.clone(),
                    property: property.clone(),
                    node,
                }),
                _ => {}
            }
        }
        self.kw_events.extend(events);
    }

    /// Buffer keyword events for a single-property change on `node`.
    fn record_kw_prop_event(
        &mut self,
        node: NodeId,
        key: &str,
        new_value: Option<PropValue>,
    ) -> Result<()> {
        if !self.kw_decls.iter().any(|(_, prop, _)| prop == key) {
            return Ok(());
        }
        let plane = self.plane;
        let labels = match graph::get_node(self.txn(), plane, node)? {
            Some(n) => n.labels,
            None => return Ok(()),
        };
        let mut new_events = Vec::new();
        for (label, property, _lang) in &self.kw_decls {
            if property == key && labels.iter().any(|l| l == label) {
                new_events.push(match &new_value {
                    Some(PropValue::Str(s)) => KwEvent::Upsert {
                        label: label.clone(),
                        property: property.clone(),
                        node,
                        text: s.clone(),
                    },
                    _ => KwEvent::Remove {
                        label: label.clone(),
                        property: property.clone(),
                        node,
                    },
                });
            }
        }
        self.kw_events.extend(new_events);
        Ok(())
    }

    /// Sets (inserts or overwrites) one property on an existing edge.
    /// Errors with `NotFound` if the edge does not exist.
    pub fn set_edge_prop(&mut self, id: EdgeId, key: &str, prop: PropDesc) -> Result<()> {
        let plane = self.plane;
        graph::set_edge_prop(self.txn(), plane, id, key, prop)?;
        self.record_change(ChangeKind::Edge, id.0, ChangeOp::Updated);
        Ok(())
    }

    /// Changes an existing edge's type. Errors `NotFound` if the edge is
    /// absent. (Edge indexes key on node labels, so a retype needs no index
    /// bookkeeping.)
    pub fn set_edge_type(&mut self, id: EdgeId, ty: &str) -> Result<()> {
        let plane = self.plane;
        if let Some(edge) = graph::get_edge(self.txn(), plane, id)?
            && edge.ty != ty
        {
            *self.counters.edge_types.entry(edge.ty).or_default() -= 1;
            *self.counters.edge_types.entry(ty.to_string()).or_default() += 1;
        }
        graph::set_edge_type(self.txn(), plane, id, ty)?;
        self.record_change(ChangeKind::Edge, id.0, ChangeOp::Updated);
        Ok(())
    }

    /// Removes one property from an existing edge; removing an absent key
    /// is not an error.
    pub fn remove_edge_prop(&mut self, id: EdgeId, key: &str) -> Result<()> {
        let plane = self.plane;
        graph::remove_edge_prop(self.txn(), plane, id, key)?;
        self.record_change(ChangeKind::Edge, id.0, ChangeOp::Updated);
        Ok(())
    }

    pub fn commit(mut self) -> Result<()> {
        // Fold the counter delta into this plane's stored row — inside the
        // txn, so the summary commits atomically with the data it counts
        // (arch/03 §5).
        if !self.counters.is_empty() {
            let plane = self.plane;
            let key = crate::storage::keys::counters_key(plane);
            let delta = std::mem::take(&mut self.counters);
            let txn = self.txn();
            let mut stored = match txn.get(TableId::Meta, &key)? {
                Some(bytes) => PlaneCounters::decode(&bytes)?,
                None => PlaneCounters::default(),
            };
            delta.apply(&mut stored);
            txn.put(TableId::Meta, &key, &stored.encode())?;
        }
        // Bump the commit sequence inside the txn (arch/02 §3) so it commits
        // atomically with the data — advances the cache's version stamp — and
        // stamp the wall-clock time for time-addressed time-travel (ROADMAP §4).
        let seq = graph::bump_commit_seq(self.txn())?;
        graph::write_commit_time(self.txn(), now_millis())?;
        let WriteTxn {
            db,
            plane,
            inner,
            events,
            kw_events,
            changes,
            ..
        } = self;
        let index_events = events.len();
        // Commit the KV first; only then mirror into the in-memory indexes.
        match inner {
            TxnInner::Memory(t) => (*t).commit()?,
            #[cfg(all(feature = "redb-backend", not(feature = "native-backend")))]
            TxnInner::Redb(t) => (*t).commit()?,
            #[cfg(feature = "native-backend")]
            TxnInner::Native(t) => (*t).commit()?,
        }
        // From here the commit is durable and visible to other readers, so
        // nothing below may turn into an `Err`: the caller would take a
        // committed write for a failed one (and retry it, or roll back its
        // own state). Every pending event is applied — one failure does not
        // skip the rest — failures are logged, and a failed vector event
        // marks the registry diverged so it is never persisted at this seq;
        // the KV stays the source of truth and the next open rebuilds.
        if !events.is_empty() {
            let mut registry = db.indexes_mut();
            let mut failed = 0usize;
            for event in events {
                if let Err(e) = apply_index_event(&mut registry, plane, event) {
                    failed += 1;
                    tracing::error!(
                        plane = plane.0,
                        error = %e,
                        "vector index event failed after a durable commit; the HNSW \
                         registry has diverged from the KV and will be rebuilt on the next open"
                    );
                }
            }
            if failed > 0 {
                db.note_index_divergence();
            }
        }
        if !kw_events.is_empty() {
            let mut registry = db.keywords_mut();
            for event in kw_events {
                apply_kw_event(&mut registry, plane, event);
            }
        }
        tracing::debug!(plane = plane.0, index_events, "write txn committed");

        // Change feed (ROADMAP §5): once the data is durable, resolve the
        // buffered mutations to a change set and hand it to any observer.
        // Skipped entirely when nobody is listening, so it costs nothing then.
        if !changes.is_empty() && db.has_change_observer() {
            match build_change_set(db, plane, seq, &changes) {
                Ok(Some(cs)) => db.notify_change(cs),
                Ok(None) => {}
                // A change-set read failing must not fail the (already durable)
                // commit — the feed is best-effort.
                Err(e) => tracing::warn!(error = %e, "change feed: skipped a commit"),
            }
        }
        Ok(())
    }
}

/// Clone a property map for the change feed with embeddings and `_`-prefixed
/// internal/provenance properties stripped (ROADMAP §5) — the same policy the
/// NL-query schema summary uses, keeping vectors and internals off the wire.
fn sanitized_properties(props: &Properties) -> Properties {
    let mut out = Properties::new();
    for (k, desc) in props.iter() {
        if k.starts_with('_') || matches!(desc.value, PropValue::Vector(_)) {
            continue;
        }
        out.insert(k.clone(), desc.clone());
    }
    out
}

/// Resolve a write txn's buffered `(kind, id, op)` mutations into a
/// [`ChangeSet`] (ROADMAP §5): collapse repeats per entity (a create-then-delete
/// cancels) and read back each surviving created/updated record at the
/// just-committed snapshot (sanitized). The buffer was already capped at
/// [`CHANGE_DETAIL_CAP`] entities as it was written; a set whose txn touched
/// more is flagged `truncated`. Returns `None` if nothing survived collapsing
/// and nothing overflowed.
fn build_change_set(
    db: &Database,
    plane: PlaneId,
    seq: u64,
    buffered: &ChangeBuffer,
) -> Result<Option<ChangeSet>> {
    use std::collections::BTreeMap;
    // Collapse per (kind, id) preserving first-seen order, tracking whether the
    // entity was created / updated / deleted in this txn.
    let mut order: Vec<(ChangeKind, u64)> = Vec::new();
    let mut flags: BTreeMap<(ChangeKind, u64), (bool, bool, bool)> = BTreeMap::new();
    for &(kind, id, op) in &buffered.entries {
        let entry = flags.entry((kind, id)).or_insert_with(|| {
            order.push((kind, id));
            (false, false, false)
        });
        match op {
            ChangeOp::Created => entry.0 = true,
            ChangeOp::Updated => entry.1 = true,
            ChangeOp::Deleted => entry.2 = true,
        }
    }

    // Net op per entity: created+deleted in the same txn cancels out.
    let mut resolved: Vec<(ChangeKind, u64, ChangeOp)> = Vec::new();
    for (kind, id) in order {
        let (created, updated, deleted) = flags[&(kind, id)];
        let op = match (created, deleted) {
            (true, true) => continue, // created then deleted → no net change
            (true, false) => ChangeOp::Created,
            (false, true) => ChangeOp::Deleted,
            (false, false) if updated => ChangeOp::Updated,
            (false, false) => continue,
        };
        resolved.push((kind, id, op));
    }
    // An overflowed buffer is worth a (possibly empty) set: the subscriber
    // learns that this seq changed more than it can see and can re-read.
    let truncated = buffered.overflowed;
    if resolved.is_empty() && !truncated {
        return Ok(None);
    }

    // Read the surviving created/updated records at the committed snapshot.
    let changes = db.engine.with_read(|txn| {
        let mut out = Vec::with_capacity(resolved.len());
        for (kind, id, op) in resolved {
            let mut change = Change {
                kind,
                op,
                id,
                labels: Vec::new(),
                node: None,
                edge: None,
            };
            if op != ChangeOp::Deleted {
                match kind {
                    ChangeKind::Node => {
                        if let Some(mut n) = graph::get_node(txn, plane, NodeId(id))? {
                            change.labels = n.labels.clone();
                            n.properties = sanitized_properties(&n.properties);
                            change.node = Some(n);
                        }
                    }
                    ChangeKind::Edge => {
                        if let Some(mut e) = graph::get_edge(txn, plane, EdgeId(id))? {
                            e.properties = sanitized_properties(&e.properties);
                            change.edge = Some(e);
                        }
                    }
                }
            }
            out.push(change);
        }
        Ok(out)
    })?;

    Ok(Some(ChangeSet {
        plane,
        seq,
        changes,
        truncated,
    }))
}

fn apply_kw_event(registry: &mut KeywordRegistry, plane: PlaneId, event: KwEvent) {
    match event {
        KwEvent::Upsert {
            label,
            property,
            node,
            text,
        } => registry.upsert(plane, &label, &property, node, &text),
        KwEvent::Remove {
            label,
            property,
            node,
        } => registry.remove_one(plane, &label, &property, node),
        KwEvent::RemoveNode(node) => registry.remove_node(node),
    }
}

/// What a replicated batch may have moved in the index registries, read off
/// its raw ops before they are applied (`Database::apply_replicated`). Only
/// key shapes are inspected — node rows by table, declarations and plane
/// rows by prefix — never values: the landed KV is re-read for those.
#[cfg(feature = "native-backend")]
#[derive(Default)]
struct ReplicatedIndexWork {
    /// Node rows written or tombstoned, in batch order, deduplicated.
    nodes: Vec<(PlaneId, NodeId)>,
    /// A vector or keyword index was declared or dropped.
    declarations_changed: bool,
    /// Plane rows tombstoned (a `drop_plane` on the master).
    dropped_planes: Vec<PlaneId>,
}

#[cfg(feature = "native-backend")]
impl ReplicatedIndexWork {
    fn from_ops(ops: &[crate::storage::engine::ReplicatedOp]) -> Self {
        use crate::storage::keys;
        let mut work = Self::default();
        for op in ops {
            match op.table {
                TableId::Nodes => {
                    // A node row with an unparseable key is not ours to mirror;
                    // the engine already accepted it, so skipping is the only
                    // option that keeps the apply infallible here.
                    if let Ok(key) = keys::parse_node_key(&op.key)
                        && !work.nodes.contains(&key)
                    {
                        work.nodes.push(key);
                    }
                }
                TableId::Meta
                    if op.key.starts_with(keys::VINDEX_PREFIX)
                        || op.key.starts_with(keys::KINDEX_PREFIX) =>
                {
                    work.declarations_changed = true;
                }
                TableId::Planes if op.value.is_none() => {
                    if let Ok(bytes) = <[u8; 4]>::try_from(op.key.as_slice()) {
                        work.dropped_planes.push(PlaneId(u32::from_be_bytes(bytes)));
                    }
                }
                _ => {}
            }
        }
        work
    }

    fn is_empty(&self) -> bool {
        self.nodes.is_empty() && !self.declarations_changed && self.dropped_planes.is_empty()
    }
}

fn apply_index_event(
    registry: &mut VectorRegistry,
    plane: PlaneId,
    event: IndexEvent,
) -> Result<()> {
    match event {
        IndexEvent::Upsert {
            label,
            property,
            node,
            vector,
        } => registry.upsert(plane, &label, &property, node, &vector),
        IndexEvent::Remove {
            label,
            property,
            node,
        } => registry.remove_one(plane, &label, &property, node),
        IndexEvent::RemoveNode(node) => registry.remove_node(node),
    }
}

/// A fluent builder for a read query (arch/04 §3). Constructs a
/// [`LogicalPlan`] one operator at a time — the builder mirrors plan
/// operators one-to-one, adding no semantics of its own (arch/03 §2) — then
/// a terminal runs it through the executor over a read snapshot.
///
/// Source methods (`scan_label`, `seek_ids`, …) set where rows come from and
/// are normally called first; step methods append to the pipeline; terminals
/// (`nodes`, `ids`, `count`, `select`) execute.
#[derive(Clone)]
pub struct QueryBuilder<'db> {
    plane: PlaneHandle<'db>,
    plan: LogicalPlan,
}

impl std::fmt::Debug for QueryBuilder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryBuilder")
            .field("plane", &self.plane.id())
            .field("plan", &self.plan)
            .finish()
    }
}

impl<'db> QueryBuilder<'db> {
    // ---- sources (set where rows originate) ------------------------------

    /// Every node in the plane (the default).
    pub fn scan_all(mut self) -> Self {
        self.plan.source = Source::ScanAll;
        self
    }

    /// Every node carrying `label`.
    pub fn scan_label(mut self, label: impl Into<String>) -> Self {
        self.plan.source = Source::ScanLabel(label.into());
        self
    }

    /// Specific node ids (ids not present in the plane are dropped).
    pub fn seek_ids(mut self, ids: impl IntoIterator<Item = NodeId>) -> Self {
        self.plan.source = Source::SeekIds(ids.into_iter().collect());
        self
    }

    /// Nodes resolved from external keys (unresolved keys are dropped).
    pub fn seek_keys<S: Into<String>>(mut self, keys: impl IntoIterator<Item = S>) -> Self {
        self.plan.source = Source::SeekKeys(keys.into_iter().map(Into::into).collect());
        self
    }

    /// Global similarity search: the `k` nodes closest to `query` by their
    /// `property` vector, seeded with a similarity score (arch/03 §4.1).
    /// `label = None` searches the whole plane.
    pub fn vector_top_k(
        mut self,
        label: Option<&str>,
        property: &str,
        query: impl Into<Vec<f32>>,
        metric: Metric,
        k: u64,
    ) -> Self {
        self.plan.source = Source::VectorTopK {
            label: label.map(str::to_string),
            property: property.to_string(),
            query: query.into(),
            metric,
            k,
            min_score: None,
        };
        self
    }

    /// Answer with a hit only when it scores at least `floor` (#124).
    ///
    /// The threshold is read on the same scale as the score the query
    /// returns, and the drop happens before `k` is filled, so a near-enough
    /// hit is never displaced by a nearer one that then fails the floor.
    /// Applies to a [`vector_top_k`](Self::vector_top_k) source; on any other
    /// source it is ignored, since there is no such scale to compare on.
    pub fn min_score(mut self, floor: f32) -> Self {
        if let Source::VectorTopK { min_score, .. } = &mut self.plan.source {
            *min_score = Some(floor);
        }
        self
    }

    /// BM25 keyword search (ROADMAP §2): the `k` nodes whose `property` best
    /// matches `query`, seeded with their relevance score. Needs a keyword
    /// index declared on `(label, property)`; empty without one. Under
    /// [`PlaneHandle::as_of`] the answer is computed from the pinned
    /// snapshot rather than the live index (see there).
    pub fn keyword_top_k(mut self, label: &str, property: &str, query: &str, k: u64) -> Self {
        self.plan.source = Source::KeywordTopK {
            label: label.to_string(),
            property: property.to_string(),
            query: query.to_string(),
            k,
        };
        self
    }

    /// Fused vector + keyword + graph-proximity retrieval as the source, so
    /// the pipeline can traverse and filter onward from the fused hits. Build
    /// `spec` with [`PlaneHandle::hybrid`] and [`HybridBuilder::spec`].
    pub fn hybrid(mut self, spec: HybridSpec) -> Self {
        self.plan.source = Source::Hybrid(Box::new(spec));
        self
    }

    /// A graph algorithm as the source (ROADMAP §1): its nodes become the
    /// rows, carrying the per-node result in the score channel. `label`
    /// scopes the algorithm's universe.
    pub fn algo(mut self, label: Option<&str>, algo: Algo) -> Self {
        self.plan.source = Source::Algo {
            label: label.map(str::to_string),
            algo,
        };
        self
    }

    // ---- steps -----------------------------------------------------------

    /// 1-hop expansion in `dir`; `edge_type = None` means any type.
    pub fn expand(mut self, dir: Dir, edge_type: Option<&str>) -> Self {
        self.plan.push(Step::Expand {
            dir,
            edge_type: edge_type.map(str::to_string),
        });
        self
    }

    pub fn expand_out(self, edge_type: &str) -> Self {
        self.expand(Dir::Out, Some(edge_type))
    }

    pub fn expand_in(self, edge_type: &str) -> Self {
        self.expand(Dir::In, Some(edge_type))
    }

    pub fn expand_both(self, edge_type: &str) -> Self {
        self.expand(Dir::Both, Some(edge_type))
    }

    /// Variable-length expansion over `min..=max` hops (walk semantics).
    pub fn expand_var(mut self, dir: Dir, edge_type: Option<&str>, min: u32, max: u32) -> Self {
        self.plan.push(Step::ExpandVar {
            dir,
            edge_type: edge_type.map(str::to_string),
            min,
            max,
        });
        self
    }

    /// Keep rows whose current node satisfies `predicate`.
    pub fn filter(mut self, predicate: Expr) -> Self {
        self.plan.push(Step::Filter(predicate));
        self
    }

    /// Graph-constrained vector search (arch/03 §4.3): rerank the current
    /// frontier by similarity of `property` to `query`, keeping the top `k`
    /// with scores — one plan, no client-side join.
    pub fn frontier_top_k(
        mut self,
        property: &str,
        query: impl Into<Vec<f32>>,
        metric: Metric,
        k: u64,
    ) -> Self {
        self.plan.push(Step::FrontierTopK {
            property: property.to_string(),
            query: query.into(),
            metric,
            k,
        });
        self
    }

    /// Similarity-guided beam traversal (arch/03 §4.4): walk toward `query`'s
    /// meaning, keeping the best `width` per step for `depth` steps.
    #[allow(clippy::too_many_arguments)]
    pub fn expand_beam(
        mut self,
        dir: Dir,
        edge_type: Option<&str>,
        property: &str,
        query: impl Into<Vec<f32>>,
        metric: Metric,
        width: u32,
        depth: u32,
    ) -> Self {
        self.plan.push(Step::ExpandBeam {
            dir,
            edge_type: edge_type.map(str::to_string),
            property: property.to_string(),
            query: query.into(),
            metric,
            width,
            depth,
        });
        self
    }

    /// Deduplicate by current node id.
    pub fn distinct(mut self) -> Self {
        self.plan.push(Step::Distinct);
        self
    }

    pub fn skip(mut self, n: u64) -> Self {
        self.plan.push(Step::Skip(n));
        self
    }

    pub fn limit(mut self, n: u64) -> Self {
        self.plan.push(Step::Limit(n));
        self
    }

    /// Sort by explicit keys (evaluated on the current node).
    pub fn sort_by(mut self, keys: Vec<SortKey>) -> Self {
        self.plan.push(Step::Sort(keys));
        self
    }

    pub fn sort_asc(self, expr: Expr) -> Self {
        self.sort_by(vec![SortKey {
            expr,
            descending: false,
        }])
    }

    pub fn sort_desc(self, expr: Expr) -> Self {
        self.sort_by(vec![SortKey {
            expr,
            descending: true,
        }])
    }

    /// Sort most-similar-first by the row score channel — the usual final
    /// step after a vector search.
    pub fn sort_by_score(self) -> Self {
        self.sort_desc(score())
    }

    // ---- projection tail (return a table, not node rows) -----------------

    /// Project each row to a tuple of named columns — `RETURN n.name,
    /// type(r)` (arch/03 §2's `Project`).
    ///
    /// A tail, not a step: [`table`](Self::table) reads it, where `nodes`/`ids`
    /// read node rows. Columns see the current node and, through `Expr::At`,
    /// any earlier pattern binding.
    pub fn project(mut self, items: impl IntoIterator<Item = ProjItem>) -> Self {
        self.tail().items = items.into_iter().collect();
        self
    }

    /// Deduplicate whole projected tuples — `RETURN DISTINCT n.file`. Two
    /// nodes in one file are one row here, two under
    /// [`distinct`](Self::distinct)'s node ids.
    pub fn project_distinct(mut self) -> Self {
        self.tail().distinct = true;
        self
    }

    /// Order the projected tuples by column index — after a projection, a
    /// column is all there is to address.
    pub fn order_by_columns(mut self, keys: impl IntoIterator<Item = TupleSortKey>) -> Self {
        self.tail().order_by = keys.into_iter().collect();
        self
    }

    /// Drop the first `n` *tuples*, after `DISTINCT` and the ordering above —
    /// where [`skip`](Self::skip) drops node rows.
    pub fn project_skip(mut self, n: u64) -> Self {
        self.tail().skip = Some(n);
        self
    }

    /// Keep at most `n` *tuples*, like [`project_skip`](Self::project_skip).
    pub fn project_limit(mut self, n: u64) -> Self {
        self.tail().limit = Some(n);
        self
    }

    /// The projection tail, created empty on first use so the setters compose
    /// in any order.
    fn tail(&mut self) -> &mut Projection {
        self.plan.project.get_or_insert_with(Projection::default)
    }

    // ---- inspection ------------------------------------------------------

    /// The plan built so far (serializable — arch/00 §2).
    pub fn plan(&self) -> &LogicalPlan {
        &self.plan
    }

    // ---- terminals (execute) ---------------------------------------------

    fn with_reader<T>(&self, f: impl FnOnce(&CachedReader) -> Result<T>) -> Result<T> {
        // Delegates to the plane handle's reader seam, so an AS OF handle runs
        // the whole query against its historical snapshot (arch/01 §5, arch/02).
        self.plane.with_reader(f)
    }

    /// Current-node ids of the matching rows, in pipeline order.
    pub fn ids(&self) -> Result<Vec<NodeId>> {
        self.with_reader(|reader| {
            exec::execute_with(&self.plan, reader, self.plane.deadline)?
                .map(|r| r.map(|row| row.head))
                .collect()
        })
    }

    /// The full current-node records of the matching rows.
    pub fn nodes(&self) -> Result<Vec<NodeRecord>> {
        self.with_reader(|reader| {
            let mut out = Vec::new();
            for r in exec::execute_with(&self.plan, reader, self.plane.deadline)? {
                let row = r?;
                if let Some(node) = reader.node(row.head)? {
                    out.push((*node).clone());
                }
            }
            Ok(out)
        })
    }

    /// The connected **subgraph** the plan matched: every node and edge that
    /// appears on any matching row's path (source → … → current node), not just
    /// the final current nodes. So a traversal like `SeekKeys → Expand` returns
    /// the seed node, the edges walked, and their targets — a graph you can
    /// plot, rather than disconnected endpoints. A non-traversal query (scan +
    /// filter) yields just the matching nodes with no edges. Nodes are ordered
    /// by id, edges by id.
    pub fn subgraph(&self) -> Result<(Vec<NodeRecord>, Vec<EdgeRecord>)> {
        use std::collections::BTreeMap;
        self.with_reader(|reader| {
            let mut nodes: BTreeMap<u64, NodeRecord> = BTreeMap::new();
            let mut edges: BTreeMap<u64, EdgeRecord> = BTreeMap::new();
            let mut add_node = |id: NodeId, reader: &CachedReader| -> Result<()> {
                if let std::collections::btree_map::Entry::Vacant(e) = nodes.entry(id.0)
                    && let Some(n) = reader.node(id)?
                {
                    e.insert((*n).clone());
                }
                Ok(())
            };
            for r in exec::execute_with(&self.plan, reader, self.plane.deadline)? {
                let row = r?;
                add_node(row.head, reader)?;
                // Each traversed edge carries its endpoints, so walking the
                // trail recovers every intermediate node *and* the source.
                for (edge_id, _) in row.path() {
                    if let Some(edge) = reader.edge(edge_id)? {
                        add_node(edge.src, reader)?;
                        add_node(edge.dst, reader)?;
                        edges.entry(edge_id.0).or_insert_with(|| (*edge).clone());
                    }
                }
            }
            Ok((nodes.into_values().collect(), edges.into_values().collect()))
        })
    }

    /// Like [`nodes`](Self::nodes) but pairs each with its similarity score
    /// (`None` for rows that never passed through a vector operator).
    pub fn scored_nodes(&self) -> Result<Vec<(NodeRecord, Option<f32>)>> {
        self.with_reader(|reader| {
            let mut out = Vec::new();
            for r in exec::execute_with(&self.plan, reader, self.plane.deadline)? {
                let row = r?;
                if let Some(node) = reader.node(row.head)? {
                    out.push(((*node).clone(), row.score));
                }
            }
            Ok(out)
        })
    }

    /// Number of matching rows.
    pub fn count(&self) -> Result<usize> {
        self.with_reader(|reader| {
            let mut n = 0usize;
            for r in exec::execute_with(&self.plan, reader, self.plane.deadline)? {
                r?;
                n += 1;
            }
            Ok(n)
        })
    }

    /// Evaluate `exprs` against each matching row — one output tuple per row
    /// (arch/03's projection, terminal form).
    ///
    /// The expressions see the row's current node and, through `Expr::At`, any
    /// earlier pattern binding; the bindings they name are folded into the
    /// plan's own so nothing is resolved that no column asked for.
    pub fn select(&self, exprs: &[Expr]) -> Result<Vec<Vec<PropValue>>> {
        let mut need = self.plan.binding_need();
        for e in exprs {
            need.add(e);
        }
        self.with_reader(|reader| {
            let mut out = Vec::new();
            for r in exec::execute_with(&self.plan, reader, self.plane.deadline)? {
                out.push(exec::row_values(reader, &r?, exprs, &need)?);
            }
            Ok(out)
        })
    }

    /// Run the plan through its projection tail — the terminal for a query
    /// that [`project`](Self::project)ed.
    ///
    /// A plan that never projected has no columns and yields one empty tuple
    /// per row; [`nodes`](Self::nodes) reads those.
    pub fn table(&self) -> Result<Table> {
        self.with_reader(|reader| exec::execute_table(&self.plan, reader, self.plane.deadline))
    }
}

/// A graph-algorithm run scoped to one plane (ROADMAP §1). Built with
/// [`PlaneHandle::algo`]. Optionally narrowed to a single label; each terminal
/// materializes the graph from one read snapshot and returns a transient,
/// read-only result.
#[derive(Clone)]
pub struct AlgoBuilder<'db> {
    plane: PlaneHandle<'db>,
    label: Option<String>,
}

impl std::fmt::Debug for AlgoBuilder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlgoBuilder")
            .field("plane", &self.plane.id())
            .field("label", &self.label)
            .finish()
    }
}

impl<'db> AlgoBuilder<'db> {
    /// Restrict the run to nodes carrying `label` (and the edges among them);
    /// otherwise the algorithm covers the whole plane.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Run `f` over a `CachedReader` bound to one read snapshot — the same
    /// read path the query executor uses (memoizes decoded records/adjacency,
    /// which the repeated neighbor/edge lookups here benefit from). Honours the
    /// plane handle's AS OF snapshot, so `plane.as_of(..).algo()` runs the
    /// algorithm over historical state.
    fn with_reader<T>(&self, f: impl FnOnce(&CachedReader) -> Result<T>) -> Result<T> {
        self.plane.with_reader(f)
    }

    /// PageRank importance scores, sorted most-important first.
    pub fn pagerank(&self, opts: PageRankOptions) -> Result<Vec<(NodeId, f64)>> {
        self.with_reader(|r| algo::pagerank(r, self.label.as_deref(), opts))
    }

    /// Weakly connected components: `(node, representative)` for every node
    /// (representative = smallest id in the component) plus the component count.
    pub fn connected_components(&self) -> Result<(Vec<(NodeId, NodeId)>, usize)> {
        self.with_reader(|r| algo::connected_components(r, self.label.as_deref()))
    }

    /// Weighted shortest path from `src` to `dst`; `None` if unreachable or an
    /// endpoint is outside the scope.
    pub fn shortest_path(
        &self,
        src: NodeId,
        dst: NodeId,
        opts: &ShortestPathOptions,
    ) -> Result<Option<algo::Path>> {
        self.with_reader(|r| algo::shortest_path(r, self.label.as_deref(), src, dst, opts))
    }

    /// Louvain community detection: `(node, representative)` for every node
    /// (representative = smallest id in the community) plus the community count.
    pub fn louvain(&self, opts: LouvainOptions) -> Result<(Vec<(NodeId, NodeId)>, usize)> {
        self.with_reader(|r| algo::louvain(r, self.label.as_deref(), opts))
    }

    /// Topological order of the scope, or a node on a cycle when the scope
    /// admits no order.
    pub fn toposort(&self, opts: &TopoSortOptions) -> Result<algo::TopoOrder> {
        self.with_reader(|r| algo::toposort(r, self.label.as_deref(), opts))
    }

    /// Cycles in the scope, each as the node list that closes it; empty when
    /// the scope is a DAG.
    pub fn cycles(&self, opts: &CyclesOptions) -> Result<Vec<Vec<NodeId>>> {
        self.with_reader(|r| algo::cycles(r, self.label.as_deref(), opts))
    }
}

// ---- hybrid retrieval (ROADMAP §2) ---------------------------------------

/// Number of top hits per primary channel used to seed the graph-proximity
/// channel, when `.graph(..)` is enabled without an explicit seed count.
const DEFAULT_GRAPH_SEEDS: usize = 10;

/// Builder for a hybrid retrieval query (ROADMAP §2). Built with
/// [`PlaneHandle::hybrid`]; add channels, then [`run`](Self::run). All channels
/// are optional, but at least one should be set. The vector channel takes a
/// *pre-embedded* query vector (the core never calls an LLM); surfaces embed
/// the query text server-side first.
pub struct HybridBuilder<'db> {
    plane: PlaneHandle<'db>,
    spec: HybridSpec,
}

impl<'db> HybridBuilder<'db> {
    /// Scope every channel to nodes carrying this label. Required when the
    /// keyword channel is used (its index is keyed on the label).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.spec.label = Some(label.into());
        self
    }

    /// Add the vector channel over `property`, ranking by distance to the
    /// (already embedded) `query` vector under `metric`.
    pub fn vector(mut self, property: impl Into<String>, query: Vec<f32>, metric: Metric) -> Self {
        self.spec.vector = Some(VectorChannel {
            property: property.into(),
            query,
            metric,
        });
        self
    }

    /// Add the BM25 keyword channel over `property` for the text `query`.
    pub fn keyword(mut self, property: impl Into<String>, query: impl Into<String>) -> Self {
        self.spec.keyword = Some(KeywordChannel {
            property: property.into(),
            query: query.into(),
        });
        self
    }

    /// Add the graph-proximity channel: seed from the strongest vector/keyword
    /// hits, expand `hops` outward, decaying the boost by `decay` per hop.
    pub fn graph(mut self, hops: u32, decay: f32) -> Self {
        self.spec.graph = Some(GraphChannel {
            hops,
            decay,
            seeds: DEFAULT_GRAPH_SEEDS,
        });
        self
    }

    /// Override the per-channel fusion weights (defaults: vector 1, keyword 1,
    /// graph 0.5).
    pub fn weights(mut self, weights: HybridWeights) -> Self {
        self.spec.weights = weights;
        self
    }

    /// Per-channel candidate pool size fetched before fusion (default 100).
    pub fn candidates(mut self, candidates: usize) -> Self {
        self.spec.candidates = candidates.max(1);
        self
    }

    /// Number of fused results to return (default 10).
    pub fn k(mut self, k: usize) -> Self {
        self.spec.k = k;
        self
    }

    /// The assembled query, ready to run — or to carry in a `Source::Hybrid`
    /// plan node so the same search can ride over the wire.
    pub fn spec(&self) -> &HybridSpec {
        &self.spec
    }

    /// Run the query: gather each enabled channel over one read snapshot and
    /// fuse them. Errors if the keyword channel is used without a label.
    ///
    /// The reader honours this handle's AS OF snapshot, so a hybrid search can
    /// run over historical state (its vector channel then scans rather than
    /// using the live index, which only answers the latest commit).
    pub fn run(&self) -> Result<Vec<HybridHit>> {
        self.plane
            .with_reader(|reader| hybrid::run(reader, &self.spec))
    }
}

#[cfg(test)]
mod lean_tests;

/// Time-travel / AS OF (ROADMAP §4). Native-backend only — the LSM engine keeps
/// prior versions keyed by commit sequence; these tests pin past snapshots and
/// check reads see the historical state.
#[cfg(all(test, feature = "native-backend"))]
mod time_travel_tests {
    use super::*;
    use crate::types::{Dir, PropDesc, PropValue};

    fn status_prop(v: &str) -> Properties {
        let mut p = Properties::new();
        p.insert("status".into(), PropDesc::new(PropValue::Str(v.into())));
        p
    }

    fn status_of(n: &NodeRecord) -> String {
        match n.properties.get("status").map(|d| &d.value) {
            Some(PropValue::Str(s)) => s.clone(),
            other => panic!("expected a status string, got {other:?}"),
        }
    }

    fn open() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("db")).unwrap();
        (dir, db)
    }

    #[test]
    fn as_of_seq_reads_the_historical_property() {
        let (_dir, db) = open();
        let plane = db.create_plane("p", Properties::new()).unwrap();

        let id = {
            let mut w = plane.write().unwrap();
            let id = w
                .create_node_with_key("n1", &["Doc"], status_prop("draft"))
                .unwrap();
            w.commit().unwrap();
            id
        };
        let s1 = db.commit_seq().unwrap();

        {
            let mut w = plane.write().unwrap();
            w.set_prop(id, "status", PropDesc::new(PropValue::Str("final".into())))
                .unwrap();
            w.commit().unwrap();
        }
        let s2 = db.commit_seq().unwrap();
        assert!(s2 > s1, "second commit must advance the sequence");

        // Live read sees the newest value.
        assert_eq!(status_of(&plane.node(id).unwrap().unwrap()), "final");

        // Pinned to s1, the same node reads its old value.
        let past = plane.as_of(AsOf::Seq(s1)).unwrap();
        assert_eq!(status_of(&past.node(id).unwrap().unwrap()), "draft");

        // A future sequence clamps to "now" (at-or-before semantics).
        let future = plane.as_of(AsOf::Seq(s2 + 100)).unwrap();
        assert_eq!(status_of(&future.node(id).unwrap().unwrap()), "final");

        // The original handle is unchanged (as_of returns a new handle).
        assert_eq!(status_of(&plane.node(id).unwrap().unwrap()), "final");
    }

    #[test]
    fn as_of_hides_edges_added_later() {
        let (_dir, db) = open();
        let plane = db.create_plane("p", Properties::new()).unwrap();

        let (a, b) = {
            let mut w = plane.write().unwrap();
            let a = w
                .create_node_with_key("a", &["N"], Properties::new())
                .unwrap();
            let b = w
                .create_node_with_key("b", &["N"], Properties::new())
                .unwrap();
            w.commit().unwrap();
            (a, b)
        };
        let before_edge = db.commit_seq().unwrap();

        {
            let mut w = plane.write().unwrap();
            w.create_edge(a, b, "LINKS", Properties::new()).unwrap();
            w.commit().unwrap();
        }

        // Now: one out-neighbour. As of `before_edge`: none.
        assert_eq!(plane.neighbors(a, Dir::Out, None).unwrap().len(), 1);
        let past = plane.as_of(AsOf::Seq(before_edge)).unwrap();
        assert!(past.neighbors(a, Dir::Out, None).unwrap().is_empty());
    }

    #[test]
    fn history_reports_the_window_and_retention_bounds_it() {
        let (_dir, db) = open();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let s_first = db.commit_seq().unwrap();

        for i in 0..4 {
            let mut w = plane.write().unwrap();
            w.create_node_with_key(&format!("n{i}"), &["N"], Properties::new())
                .unwrap();
            w.commit().unwrap();
        }
        let (oldest, latest) = db.history().unwrap();
        assert_eq!(latest, db.commit_seq().unwrap());
        assert!(
            oldest <= s_first,
            "unbounded history reaches the first commit"
        );

        // Bounding retention refuses reads older than the window.
        db.set_retention(Some(1));
        assert!(
            plane.as_of(AsOf::Seq(s_first)).is_err(),
            "a commit below the retained floor must be rejected"
        );
        // A recent point still resolves.
        assert!(plane.as_of(AsOf::Seq(latest)).is_ok());
        db.set_retention(None); // restore unbounded
        assert!(plane.as_of(AsOf::Seq(s_first)).is_ok());
    }

    #[test]
    fn as_of_time_resolves_at_or_before() {
        let (_dir, db) = open();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let id = {
            let mut w = plane.write().unwrap();
            let id = w
                .create_node_with_key("n1", &["Doc"], status_prop("v1"))
                .unwrap();
            w.commit().unwrap();
            id
        };

        // Far future → newest state.
        let future = plane.as_of(AsOf::Time(i64::MAX)).unwrap();
        assert_eq!(status_of(&future.node(id).unwrap().unwrap()), "v1");

        // The epoch predates every real commit → resolves to the empty graph.
        let epoch = plane.as_of(AsOf::Time(0)).unwrap();
        assert!(epoch.node(id).unwrap().is_none());
    }

    #[test]
    fn as_of_vector_search_is_historical() {
        // A declared HNSW index reflects only the latest commit, so a
        // time-travelling vector search must brute-force the snapshot: a node
        // added after the pinned point must not appear in its results.
        use crate::storage::vector::Metric;

        fn embed(v: f32) -> Properties {
            let mut p = Properties::new();
            p.insert(
                "embedding".into(),
                PropDesc::new(PropValue::Vector(vec![v, 0.0])),
            );
            p
        }

        let (_dir, db) = open();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        plane
            .ensure_vector_index("Doc", "embedding", Metric::Cosine)
            .unwrap();

        let a = {
            let mut w = plane.write().unwrap();
            let a = w.create_node_with_key("a", &["Doc"], embed(1.0)).unwrap();
            w.commit().unwrap();
            a
        };
        let s1 = db.commit_seq().unwrap();

        // A second, closer-to-the-query node lands later.
        {
            let mut w = plane.write().unwrap();
            w.create_node_with_key("b", &["Doc"], embed(0.9)).unwrap();
            w.commit().unwrap();
        }

        let query = vec![0.95f32, 0.0];
        // Live: both nodes are candidates.
        let now = plane
            .query()
            .vector_top_k(Some("Doc"), "embedding", query.clone(), Metric::Cosine, 10)
            .ids()
            .unwrap();
        assert_eq!(now.len(), 2);

        // As of s1: only `a` existed, so `b` cannot appear even though the live
        // index knows it.
        let past = plane
            .as_of(AsOf::Seq(s1))
            .unwrap()
            .query()
            .vector_top_k(Some("Doc"), "embedding", query, Metric::Cosine, 10)
            .ids()
            .unwrap();
        assert_eq!(past, vec![a]);
    }

    #[test]
    fn as_of_keyword_and_hybrid_search_answer_from_the_snapshot() {
        // The BM25 registry is only ever the latest commit's, so a
        // time-travelling keyword (and hybrid-keyword) search must compute
        // its answer from the pinned snapshot, as vector search brute-forces
        // it: nodes the snapshot held as matching Docs are found — even ones
        // deleted, relabelled or re-texted since — and nodes that only match
        // on their later text (or were created later) are not.
        use crate::text::Language;

        fn body(text: &str) -> Properties {
            let mut p = Properties::new();
            p.insert("body".into(), PropDesc::new(PropValue::Str(text.into())));
            p
        }
        fn text(t: &str) -> PropDesc {
            PropDesc::new(PropValue::Str(t.into()))
        }

        let (_dir, db) = open();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        plane
            .ensure_keyword_index("Doc", "body", Language::English)
            .unwrap();

        let (a, gone, relabelled, retexted, later_match) = {
            let mut w = plane.write().unwrap();
            let a = w
                .create_node(&["Doc"], body("graph databases store nodes"))
                .unwrap();
            let gone = w
                .create_node(&["Doc"], body("graph databases store edges"))
                .unwrap();
            let relabelled = w
                .create_node(&["Doc"], body("graph databases store planes"))
                .unwrap();
            let retexted = w
                .create_node(&["Doc"], body("graph databases store trees"))
                .unwrap();
            let later_match = w.create_node(&["Doc"], body("apples")).unwrap();
            w.commit().unwrap();
            (a, gone, relabelled, retexted, later_match)
        };
        let s1 = db.commit_seq().unwrap();

        // After the point: a better-matching node appears, one is deleted,
        // one loses the indexed label, one's text stops matching and one's
        // starts.
        {
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], body("graph graph graph databases"))
                .unwrap();
            w.delete_node(gone).unwrap();
            w.set_labels(relabelled, &["Note"]).unwrap();
            w.set_prop(retexted, "body", text("apples")).unwrap();
            w.set_prop(later_match, "body", text("graph databases store fruit"))
                .unwrap();
            w.commit().unwrap();
        }

        let live = plane
            .query()
            .keyword_top_k("Doc", "body", "graph databases", 10)
            .ids()
            .unwrap();
        assert_eq!(
            live.len(),
            3,
            "live: the survivor, the newcomer and the node whose text now matches"
        );
        assert!(live.contains(&later_match) && !live.contains(&retexted));

        // As of s1 the four equal-length matching bodies tie, so the answer is
        // in id order — and it is the snapshot's answer, not a filter over the
        // live one: `gone`, `relabelled` and `retexted` are back, `later_match`
        // (then "apples") is not.
        let expected = vec![a, gone, relabelled, retexted];
        let past = plane.as_of(AsOf::Seq(s1)).unwrap();
        let hits = past.keyword_search("Doc", "body", "graph databases", 10);
        let ids: Vec<NodeId> = hits.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            ids, expected,
            "the plane-level search answers from the snapshot"
        );
        assert!(
            hits.windows(2).all(|w| w[0].1 == w[1].1),
            "scores come from the snapshot's corpus, where the four bodies tie: {hits:?}"
        );

        let ids = past
            .query()
            .keyword_top_k("Doc", "body", "graph databases", 10)
            .ids()
            .unwrap();
        assert_eq!(ids, expected, "the query source answers from the snapshot");

        let hybrid: Vec<NodeId> = past
            .hybrid()
            .label("Doc")
            .keyword("body", "graph databases")
            .k(10)
            .run()
            .unwrap()
            .into_iter()
            .map(|h| h.node)
            .collect();
        assert_eq!(
            hybrid, expected,
            "the hybrid keyword channel answers from the snapshot"
        );
    }

    #[test]
    fn as_of_survives_compaction() {
        // With unbounded retention, an old snapshot stays readable even after
        // enough commits to trigger compaction (the versions aren't reclaimed).
        let (_dir, db) = open();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let id = {
            let mut w = plane.write().unwrap();
            let id = w
                .create_node_with_key("n1", &["Doc"], status_prop("original"))
                .unwrap();
            w.commit().unwrap();
            id
        };
        let s1 = db.commit_seq().unwrap();

        // Churn the same key many times to build several versions/runs.
        for i in 0..64 {
            let mut w = plane.write().unwrap();
            w.set_prop(
                id,
                "status",
                PropDesc::new(PropValue::Str(format!("rev{i}"))),
            )
            .unwrap();
            w.commit().unwrap();
        }

        let past = plane.as_of(AsOf::Seq(s1)).unwrap();
        assert_eq!(status_of(&past.node(id).unwrap().unwrap()), "original");
    }
}

/// Commit-time change feed (ROADMAP §5). Backend-agnostic, so these run on the
/// in-memory engine.
#[cfg(test)]
mod change_feed_tests {
    use super::*;
    use crate::types::{PropDesc, PropValue};
    use std::sync::Mutex;

    fn collector(db: &Database) -> Arc<Mutex<Vec<ChangeSet>>> {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let into = sink.clone();
        db.on_change(move |cs| into.lock().unwrap().push(cs));
        sink
    }

    fn props(pairs: &[(&str, PropValue)]) -> Properties {
        let mut p = Properties::new();
        for (k, v) in pairs {
            p.insert((*k).into(), PropDesc::new(v.clone()));
        }
        p
    }

    /// A bulk load of more entities than the detail cap yields exactly the
    /// cap, in id order, flagged truncated — and the txn buffered no more
    /// than that: entities past the cap are never tracked, while entities
    /// within it still collapse (a create-then-delete cancels).
    #[test]
    fn a_large_commit_is_capped_at_the_source_and_flagged_truncated() {
        let db = Database::in_memory().unwrap();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let sink = collector(&db);

        let nodes: Vec<BulkNode<'_>> = (0..CHANGE_DETAIL_CAP + 44)
            .map(|_| BulkNode {
                external_key: None,
                labels: &["Doc"],
                props: Properties::new(),
            })
            .collect();
        let first = {
            let mut w = plane.write().unwrap();
            let stats = w.bulk_load(nodes, Vec::new()).unwrap();
            assert_eq!(w.changes.tracked.len(), CHANGE_DETAIL_CAP);
            assert_eq!(w.changes.entries.len(), CHANGE_DETAIL_CAP);
            assert!(w.changes.overflowed);
            // Deleting a tracked node in the same txn cancels its create;
            // deleting an untracked one changes nothing in the buffer.
            w.delete_node(NodeId(stats.node_start)).unwrap();
            w.delete_node(NodeId(stats.node_start + stats.nodes - 1))
                .unwrap();
            assert_eq!(w.changes.entries.len(), CHANGE_DETAIL_CAP + 1);
            w.commit().unwrap();
            stats.node_start
        };

        let sets = sink.lock().unwrap();
        assert_eq!(sets.len(), 1);
        assert!(sets[0].truncated);
        assert_eq!(sets[0].changes.len(), CHANGE_DETAIL_CAP - 1);
        let ids: Vec<u64> = sets[0].changes.iter().map(|c| c.id).collect();
        let expected: Vec<u64> = (first + 1..first + CHANGE_DETAIL_CAP as u64).collect();
        assert_eq!(ids, expected, "the first cap-many entities, in order");
        assert!(sets[0].changes.iter().all(|c| c.op == ChangeOp::Created));
    }

    #[test]
    fn create_update_delete_are_reported() {
        let db = Database::in_memory().unwrap();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let sink = collector(&db);

        let id = {
            let mut w = plane.write().unwrap();
            let id = w
                .create_node_with_key("n1", &["Doc"], props(&[("title", "hi".into())]))
                .unwrap();
            w.commit().unwrap();
            id
        };
        {
            let mut w = plane.write().unwrap();
            w.set_prop(id, "title", PropDesc::new(PropValue::Str("bye".into())))
                .unwrap();
            w.commit().unwrap();
        }
        {
            let mut w = plane.write().unwrap();
            w.delete_node(id).unwrap();
            w.commit().unwrap();
        }

        let sets = sink.lock().unwrap();
        assert_eq!(sets.len(), 3, "one change set per commit");

        assert_eq!(sets[0].changes[0].op, ChangeOp::Created);
        assert_eq!(sets[0].changes[0].kind, ChangeKind::Node);
        assert_eq!(sets[0].changes[0].id, id.0);
        assert_eq!(sets[0].changes[0].labels, vec!["Doc".to_string()]);
        assert!(sets[0].changes[0].node.is_some());

        assert_eq!(sets[1].changes[0].op, ChangeOp::Updated);

        assert_eq!(sets[2].changes[0].op, ChangeOp::Deleted);
        assert!(
            sets[2].changes[0].node.is_none(),
            "deleted carries no record"
        );

        assert!(sets[1].seq > sets[0].seq && sets[2].seq > sets[1].seq);
    }

    #[test]
    fn embeddings_and_inner_props_are_stripped() {
        let db = Database::in_memory().unwrap();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let sink = collector(&db);
        {
            let mut w = plane.write().unwrap();
            w.create_node_with_key(
                "n",
                &["Doc"],
                props(&[
                    ("title", PropValue::Str("x".into())),
                    ("embedding", PropValue::Vector(vec![0.1, 0.2])),
                    ("_model", PropValue::Str("provenance".into())),
                ]),
            )
            .unwrap();
            w.commit().unwrap();
        }
        let sets = sink.lock().unwrap();
        let rec = sets[0].changes[0].node.as_ref().unwrap();
        assert!(rec.properties.contains_key("title"));
        assert!(
            !rec.properties.contains_key("embedding"),
            "embedding vector stripped from the feed"
        );
        assert!(
            !rec.properties.contains_key("_model"),
            "underscore-prefixed inner prop stripped from the feed"
        );
    }

    #[test]
    fn create_then_delete_in_one_txn_cancels() {
        let db = Database::in_memory().unwrap();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let sink = collector(&db);
        {
            let mut w = plane.write().unwrap();
            let id = w.create_node(&["Doc"], Properties::new()).unwrap();
            w.delete_node(id).unwrap();
            w.commit().unwrap();
        }
        assert!(
            sink.lock().unwrap().is_empty(),
            "a create+delete in the same commit is no net change"
        );
    }

    #[test]
    fn edges_are_reported() {
        let db = Database::in_memory().unwrap();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let (a, b) = {
            let mut w = plane.write().unwrap();
            let a = w.create_node(&["N"], Properties::new()).unwrap();
            let b = w.create_node(&["N"], Properties::new()).unwrap();
            w.commit().unwrap();
            (a, b)
        };
        let sink = collector(&db); // after the node creates, so we only see the edge
        {
            let mut w = plane.write().unwrap();
            w.create_edge(a, b, "LINKS", Properties::new()).unwrap();
            w.commit().unwrap();
        }
        let sets = sink.lock().unwrap();
        assert_eq!(sets.len(), 1);
        let c = &sets[0].changes[0];
        assert_eq!(c.kind, ChangeKind::Edge);
        assert_eq!(c.op, ChangeOp::Created);
        assert!(c.edge.is_some());
    }

    #[test]
    fn no_observer_is_a_no_op() {
        // A commit with no registered observer must still succeed (and cheaply).
        let db = Database::in_memory().unwrap();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let mut w = plane.write().unwrap();
        w.create_node(&["N"], Properties::new()).unwrap();
        w.commit().unwrap();
    }

    /// The maintained counters agree with a fresh count after every kind of
    /// mutation — creates, bulk load, label rewrites, edge retyping,
    /// deletion with its cascade (arch/03 §5).
    #[test]
    fn counters_track_every_mutation() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();

        let (a, b, e1);
        {
            let mut w = plane.write().unwrap();
            a = w
                .create_node(&["Person", "Admin"], Properties::new())
                .unwrap();
            b = w
                .create_node_with_key("b", &["Person"], Properties::new())
                .unwrap();
            e1 = w.create_edge(a, b, "KNOWS", Properties::new()).unwrap();
            w.commit().unwrap();
        }
        let c = plane.counters().unwrap();
        assert_eq!((c.nodes, c.edges), (2, 1));
        assert_eq!(c.labels["Person"], 2);
        assert_eq!(c.labels["Admin"], 1);
        assert_eq!(c.edge_types["KNOWS"], 1);

        // Bulk load folds in one row write, same numbers.
        {
            let mut w = plane.write().unwrap();
            w.bulk_load(
                vec![
                    BulkNode {
                        external_key: Some("c"),
                        labels: &["Doc"],
                        props: Properties::new(),
                    },
                    BulkNode {
                        external_key: Some("d"),
                        labels: &["Doc"],
                        props: Properties::new(),
                    },
                ],
                vec![BulkEdge {
                    src_key: "c",
                    dst_key: "d",
                    ty: "CITES",
                    props: Properties::new(),
                }],
            )
            .unwrap();
            w.commit().unwrap();
        }
        let c = plane.counters().unwrap();
        assert_eq!((c.nodes, c.edges), (4, 2));
        assert_eq!(c.labels["Doc"], 2);
        assert_eq!(c.edge_types["CITES"], 1);

        // Relabel and retype adjust both sides.
        {
            let mut w = plane.write().unwrap();
            w.set_labels(a, &["Owner"]).unwrap();
            w.set_edge_type(e1, "MANAGES").unwrap();
            w.commit().unwrap();
        }
        let c = plane.counters().unwrap();
        assert_eq!(c.labels["Person"], 1);
        assert_eq!(c.labels.get("Admin"), None, "a zero count leaves the map");
        assert_eq!(c.labels["Owner"], 1);
        assert_eq!(c.edge_types.get("KNOWS"), None);
        assert_eq!(c.edge_types["MANAGES"], 1);

        // Deleting a node cascades to its incident edges — counted too.
        {
            let mut w = plane.write().unwrap();
            w.delete_node(a).unwrap();
            w.commit().unwrap();
        }
        let c = plane.counters().unwrap();
        assert_eq!((c.nodes, c.edges), (3, 1));
        assert_eq!(c.labels.get("Owner"), None);
        assert_eq!(c.edge_types.get("MANAGES"), None);

        // The maintained row and a fresh scan must always agree.
        let cat = plane.catalog().unwrap();
        assert_eq!((c.nodes, c.edges), (cat.node_count, cat.edge_count));
    }

    /// A label named twice is one label: stored once, counted once, and
    /// forgotten once when the node goes.
    #[test]
    fn a_label_named_twice_is_one_label() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let (a, b);
        {
            let mut w = plane.write().unwrap();
            a = w.create_node(&["A", "A", "B"], Properties::new()).unwrap();
            b = w.create_node(&["C"], Properties::new()).unwrap();
            w.bulk_load(
                vec![BulkNode {
                    external_key: Some("k"),
                    labels: &["K", "K"],
                    props: Properties::new(),
                }],
                vec![],
            )
            .unwrap();
            w.set_labels(b, &["D", "D"]).unwrap();
            w.commit().unwrap();
        }
        assert_eq!(plane.node(a).unwrap().unwrap().labels, vec!["A", "B"]);
        assert_eq!(plane.node(b).unwrap().unwrap().labels, vec!["D"]);
        let c = plane.counters().unwrap();
        let cat = plane.catalog().unwrap();
        for label in ["A", "B", "D", "K"] {
            assert_eq!(c.labels[label], 1, "counter {label}");
            assert_eq!(cat.labels[label].count, 1, "catalog {label}");
        }
        {
            let mut w = plane.write().unwrap();
            w.delete_node(a).unwrap();
            w.commit().unwrap();
        }
        assert_eq!(plane.counters().unwrap().labels.get("A"), None);
    }

    /// A plane reports the key prefixes it holds, grouped by what produced
    /// them, so a caller can see that a TS key is prefixed with a manifest name
    /// and not a directory (issue #40). Derived by scanning: nothing declares it.
    #[test]
    fn the_catalog_reports_the_key_prefixes_it_scanned() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let by = |who: &str| {
            let mut p = Properties::new();
            p.insert(
                "_generated_by".into(),
                PropDesc::new(PropValue::Str(who.into())),
            );
            p
        };
        {
            let mut w = plane.write().unwrap();
            w.create_node_with_key("highway_bridge-3.0/src/App", &["Module"], by("ts@2"))
                .unwrap();
            w.create_node_with_key("highway_bridge-3.0/src/Nav", &["Module"], by("ts@2"))
                .unwrap();
            w.create_node_with_key("@acme/web/src/App", &["Module"], by("ts@2"))
                .unwrap();
            w.create_node_with_key(
                "dr_strange_core::compact::resolve",
                &["Function"],
                by("rust@3"),
            )
            .unwrap();
            // No separator: nothing to teach, so it files no prefix.
            w.create_node_with_key("loose", &["Module"], by("ts@2"))
                .unwrap();
            // No producer: a model entity or document page follows no plugin.
            w.create_node_with_key("notes/one", &["Page"], Properties::new())
                .unwrap();
            w.commit().unwrap();
        }

        let cat = plane.catalog().unwrap();
        assert_eq!(
            cat.key_prefixes["ts@2"],
            ["@acme".to_string(), "highway_bridge-3.0".to_string()]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            "two packages, deduplicated, and `loose` contributes nothing"
        );
        assert_eq!(cat.key_prefixes["rust@3"].len(), 1);
        assert_eq!(
            cat.key_prefixes[crate::compute::catalog::UNATTRIBUTED],
            ["notes".to_string()]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            "a node no plugin claims is filed apart, not attributed to one"
        );
    }

    /// The database roll-up sums planes, and dropping a plane drops its row
    /// with it.
    #[test]
    fn counters_roll_up_and_drop_with_the_plane() {
        let db = Database::in_memory().unwrap();
        let extra = db.create_plane("extra", Properties::new()).unwrap();
        {
            let mut w = db.plane("startup").unwrap().write().unwrap();
            w.create_node(&["A"], Properties::new()).unwrap();
            w.commit().unwrap();
        }
        {
            let mut w = extra.write().unwrap();
            w.create_node(&["B"], Properties::new()).unwrap();
            w.create_node(&["B"], Properties::new()).unwrap();
            w.commit().unwrap();
        }
        let all = db.counters().unwrap();
        assert_eq!(all.nodes, 3);
        assert_eq!(all.labels["B"], 2);

        let id = extra.id();
        db.drop_plane(id).unwrap();
        let all = db.counters().unwrap();
        assert_eq!(all.nodes, 1);
        assert_eq!(all.labels.get("B"), None);
    }

    /// A database written before counters existed gets its rows backfilled
    /// at open — proven by deleting the row out from under a live database
    /// and reopening.
    #[cfg(feature = "native-backend")]
    #[test]
    fn counters_backfill_on_open() {
        let dir = std::env::temp_dir().join(format!("drsg-counters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        {
            let db = Database::open(&dir).unwrap();
            let plane = db.plane("startup").unwrap();
            {
                let mut w = plane.write().unwrap();
                w.create_node(&["X"], Properties::new()).unwrap();
                w.create_node(&["X"], Properties::new()).unwrap();
                w.commit().unwrap();
            }
            // Simulate the pre-migration on-disk state: no counters row.
            db.engine
                .with_write(|txn| {
                    txn.delete(
                        TableId::Meta,
                        &crate::storage::keys::counters_key(plane.id()),
                    )
                })
                .unwrap();
        }
        let db = Database::open(&dir).unwrap();
        let c = db.plane("startup").unwrap().counters().unwrap();
        assert_eq!(c.nodes, 2);
        assert_eq!(c.labels["X"], 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, feature = "native-backend"))]
mod maintenance_tests {
    use super::*;

    /// A flush that fails after its commit is durable is remembered by the
    /// engine; the `Database` surfaces it, and a later successful pass clears
    /// it. Without the surface, `drsg check` and `db.stats` would report a
    /// healthy database whose memtable and WAL grow without bound.
    #[test]
    fn a_failed_flush_is_visible_through_the_database_until_one_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        // Threshold 1: every commit flushes, so the injected SST fault is hit
        // by the first write after it is armed.
        let engine = NativeEngine::open_with_threshold(&path, 1).unwrap();
        let db = Database::init(
            Engine::Native(Box::new(engine)),
            Some(sidecar_path(&path)),
            Some(keyword_sidecar_path(&path)),
        )
        .unwrap();
        assert_eq!(
            db.last_maintenance_error(),
            None,
            "a fresh database is clean"
        );

        let plane = db.plane("startup").unwrap();
        match &db.engine {
            Engine::Native(e) => e.arm_sst_write_fault(),
            #[allow(unreachable_patterns)]
            _ => unreachable!(),
        }
        {
            let mut w = plane.write().unwrap();
            w.create_node_with_key("n1", &["Doc"], Properties::new())
                .unwrap();
            w.commit()
                .expect("the batch is durable and published; commit is Ok");
        }
        let err = db
            .last_maintenance_error()
            .expect("the failed flush is remembered");
        assert!(err.contains("injected fault"), "{err}");

        // The next commit retries maintenance; once it succeeds the slot clears.
        {
            let mut w = plane.write().unwrap();
            w.create_node_with_key("n2", &["Doc"], Properties::new())
                .unwrap();
            w.commit().unwrap();
        }
        assert_eq!(db.last_maintenance_error(), None);
    }
}

/// A database written while a label named twice counted as two.
#[cfg(all(test, feature = "native-backend"))]
mod recount_tests {
    use super::*;
    use crate::storage::{codec, keys};

    /// Leaves at `path` what version 3.3.1 left after creating one node
    /// labelled `["A", "A"]`: the repeat in its record, 2 in the row, no mark.
    fn written_before(path: &Path) -> NodeId {
        let db = Database::open(path).unwrap();
        let id = {
            let mut w = db.plane("startup").unwrap().write().unwrap();
            let id = w.create_node(&["A"], Properties::new()).unwrap();
            w.commit().unwrap();
            id
        };
        db.engine
            .with_write(|txn| {
                let a = graph::intern_label(txn, "A")?;
                let record = codec::encode_node_record(None, &[a, a], &Properties::new());
                let node = keys::node_key(PlaneId::STARTUP, id);
                txn.put(TableId::Nodes, &node, &record)?;
                let mut row = catalog::count(txn, PlaneId::STARTUP)?;
                row.labels.insert("A".into(), 2);
                let key = keys::counters_key(PlaneId::STARTUP);
                txn.put(TableId::Meta, &key, &row.encode())?;
                txn.delete(TableId::Meta, keys::META_COUNTERS_DISTINCT)
            })
            .unwrap();
        id
    }

    /// How many nodes the stored row counts under `A`.
    fn counted(db: &Database) -> Option<u64> {
        let row = db.plane("startup").unwrap().counters().unwrap();
        row.labels.get("A").copied()
    }

    #[test]
    fn an_older_databases_labels_are_recounted_once_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let id = written_before(&path);

        let db = Database::open(&path).unwrap();
        assert_eq!(counted(&db), Some(1));
        let seq = db.commit_seq().unwrap();
        drop(db);
        let db = Database::open(&path).unwrap();
        assert_eq!(db.commit_seq().unwrap(), seq, "the recount runs once");

        let mut w = db.plane("startup").unwrap().write().unwrap();
        w.delete_node(id).unwrap();
        w.commit().unwrap();
        assert_eq!(counted(&db), None, "no count outlives its node");
    }

    #[test]
    fn a_replica_leaves_the_recount_to_its_master() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        written_before(&path);
        let seq = Database::open_read_only(&path)
            .unwrap()
            .commit_seq()
            .unwrap();
        let db = Database::open_read_only(&path).unwrap();
        assert_eq!(db.commit_seq().unwrap(), seq);
        assert_eq!(
            counted(&db),
            Some(2),
            "a replica writes no commit of its own"
        );
        drop(db);
        assert_eq!(counted(&Database::open(&path).unwrap()), Some(1));
    }
}

/// The commit sequence is the graph cache's version stamp (arch/02 §3), so
/// which writes move it decides which writes flush the cache.
#[cfg(test)]
mod cache_stamp_tests {
    use super::*;

    /// Decoded through the query path's reader, so a shared `Arc` between two
    /// calls is proof the second came from the cross-query L2.
    fn read_arc(plane: &PlaneHandle<'_>, id: NodeId) -> Arc<NodeRecord> {
        plane
            .with_reader(|r| Ok(r.node(id)?.expect("node exists")))
            .unwrap()
    }

    #[test]
    fn recording_a_query_keeps_the_cache_warm() {
        let db = Database::in_memory().unwrap();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let id = {
            let mut w = plane.write().unwrap();
            let id = w.create_node(&["Doc"], Properties::new()).unwrap();
            w.commit().unwrap();
            id
        };
        let seq = db.commit_seq().unwrap();
        let first = read_arc(&plane, id);

        // History is bookkeeping, not graph data: the stamp must not move, so
        // the next query's read is the same decoded record — an L2 hit.
        let recorded = db.record_query("p", "MATCH (n) RETURN n", 10).unwrap();
        assert_eq!(
            db.commit_seq().unwrap(),
            seq,
            "history does not bump the seq"
        );
        assert!(Arc::ptr_eq(&first, &read_arc(&plane, id)), "cache survived");
        assert_eq!(
            db.recorded_query(recorded).unwrap().map(|r| r.query),
            Some("MATCH (n) RETURN n".to_string()),
            "the history row still landed"
        );

        // A graph write still flushes (the exact-match invariant is intact).
        {
            let mut w = plane.write().unwrap();
            w.set_prop(id, "k", PropDesc::new(PropValue::Int(1)))
                .unwrap();
            w.commit().unwrap();
        }
        assert!(db.commit_seq().unwrap() > seq);
        let fresh = read_arc(&plane, id);
        assert!(!Arc::ptr_eq(&first, &fresh));
        assert!(fresh.properties.contains_key("k"));
    }

    /// A read-only replica still refuses history writes: unstamped is not
    /// unchecked.
    #[cfg(feature = "native-backend")]
    #[test]
    fn recording_a_query_respects_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_read_only(dir.path().join("db")).unwrap();
        assert!(matches!(
            db.record_query("startup", "q", 10),
            Err(Error::ReadOnly(_))
        ));
    }
}

#[cfg(all(test, feature = "native-backend"))]
mod index_divergence_tests {
    use super::*;
    use crate::types::{PropDesc, PropValue};

    fn embed(v: f32) -> Properties {
        let mut p = Properties::new();
        p.insert(
            "embedding".into(),
            PropDesc::new(PropValue::Vector(vec![v, 0.0])),
        );
        p
    }

    fn declared(db: &Database) -> Vec<(String, String, Metric)> {
        db.plane("startup").unwrap().vector_indexes()
    }

    #[test]
    fn a_failed_index_event_after_commit_is_absorbed_and_the_rest_still_apply() {
        // The KV commit is durable before the registries are mirrored, so a
        // failing vector event must not become an `Err` from `commit()` (the
        // caller would take a landed write for a failed one), must not stop
        // the remaining events, and must mark the registry diverged so it is
        // never persisted at this seq.
        use crate::text::Language;

        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane
            .ensure_vector_index("Doc", "embedding", Metric::Cosine)
            .unwrap();
        plane
            .ensure_keyword_index("Doc", "body", Language::English)
            .unwrap();
        fn doc(v: f32, body: &str) -> Properties {
            let mut p = embed(v);
            p.insert("body".into(), PropDesc::new(PropValue::Str(body.into())));
            p
        }

        db.indexes_mut().fail_next_upsert();
        let mut w = plane.write().unwrap();
        let first = w.create_node(&["Doc"], doc(1.0, "graph one")).unwrap();
        let second = w.create_node(&["Doc"], doc(0.9, "graph two")).unwrap();
        w.commit()
            .expect("a failed index event never fails a durable commit");

        assert!(plane.node(first).unwrap().is_some() && plane.node(second).unwrap().is_some());
        assert!(db.indexes_diverged(), "the failure was recorded");
        // The first vector event was the one that failed; the second still
        // applied, as did both keyword events.
        let vector_hits = plane
            .query()
            .vector_top_k(Some("Doc"), "embedding", vec![1.0, 0.0], Metric::Cosine, 10)
            .ids()
            .unwrap();
        assert_eq!(
            vector_hits,
            vec![second],
            "later vector events were not skipped"
        );
        let mut keyword_hits: Vec<NodeId> = plane
            .keyword_search("Doc", "body", "graph", 10)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        keyword_hits.sort();
        assert_eq!(
            keyword_hits,
            vec![first, second],
            "keyword events still applied"
        );
    }

    #[test]
    fn a_diverged_registry_is_never_persisted_and_the_next_open_rebuilds() {
        // A vector-index event that fails after its commit is durable leaves
        // the in-memory registry behind the KV. That registry must not reach
        // the sidecar (or a snapshot) stamped with the current sequence, or
        // the next open would load the divergence back instead of rebuilding.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        {
            let db = Database::open(&path).unwrap();
            let plane = db.plane("startup").unwrap();
            plane
                .ensure_vector_index("Doc", "embedding", Metric::Cosine)
                .unwrap();
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], embed(1.0)).unwrap();
            w.commit().unwrap();
        }
        assert!(
            sidecar_path(&path).exists(),
            "a clean close saves the sidecar"
        );

        let restored_path = dir.path().join("restored");
        {
            let db = Database::open(&path).unwrap();
            let plane = db.plane("startup").unwrap();
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], embed(0.9)).unwrap();
            w.commit().unwrap();
            // Stand in for the failed event: the live registry is now wrong
            // (here: empty) and the database knows it.
            *db.indexes_mut() = VectorRegistry::new();
            db.note_index_divergence();
            assert!(
                declared(&db).is_empty(),
                "the live registry really is diverged"
            );

            // A snapshot taken now embeds a rebuild from the KV, not the
            // diverged registry: the restored database knows the index.
            let mut bytes = Vec::new();
            db.snapshot(&mut bytes).unwrap();
            let restored = Database::open(&restored_path).unwrap();
            restored.restore(bytes.as_slice()).unwrap();
            assert_eq!(
                declared(&restored).len(),
                1,
                "snapshot carried a fresh registry"
            );
        }
        assert!(
            !sidecar_path(&path).exists(),
            "the diverged registry was not saved and the stale sidecar was removed"
        );

        {
            let db = Database::open(&path).unwrap();
            assert_eq!(
                declared(&db).len(),
                1,
                "reopen rebuilt the index from the KV"
            );
            let hits = db
                .plane("startup")
                .unwrap()
                .query()
                .vector_top_k(Some("Doc"), "embedding", vec![1.0, 0.0], Metric::Cosine, 10)
                .ids()
                .unwrap();
            assert_eq!(hits.len(), 2, "both committed nodes are indexed again");
            assert!(!db.indexes_diverged(), "a fresh open starts clean");
        }
        assert!(sidecar_path(&path).exists(), "a clean handle saves again");
    }
}

#[cfg(test)]
mod vector_coercion_tests {
    use super::*;
    use crate::types::{PropDesc, PropValue};

    /// A realistic embedding width: wide enough to be read as one on width
    /// alone (see [`MIN_INFERRED_DIM`]).
    const DIM: usize = 16;

    fn list(len: usize, first: f64) -> PropDesc {
        let mut vals: Vec<PropValue> = vec![PropValue::Float(first)];
        vals.extend((1..len).map(|i| PropValue::Float(i as f64 / 100.0)));
        PropDesc::new(PropValue::List(vals))
    }

    fn props(key: &str, desc: PropDesc) -> Properties {
        [(key.to_string(), desc)].into_iter().collect()
    }

    fn vector_of(plane: &PlaneHandle<'_>, id: NodeId, key: &str) -> Option<Vec<f32>> {
        match plane.node(id).unwrap()?.properties.get(key)?.value.clone() {
            PropValue::Vector(v) => Some(v),
            _ => None,
        }
    }

    fn indexed_plane() -> Database {
        let db = Database::in_memory().unwrap();
        db.plane("startup")
            .unwrap()
            .ensure_vector_index("Doc", "emb", Metric::L2)
            .unwrap();
        db
    }

    /// A client that sends a JSON array for an indexed property means an
    /// embedding. Stored as a list it would be indexed as nothing and every
    /// search over it would answer empty (#112), so it is promoted — and the
    /// node is then findable by vector search, which is the whole point.
    #[test]
    fn a_numeric_array_becomes_a_vector_where_an_index_names_it() {
        let db = indexed_plane();
        let plane = db.plane("startup").unwrap();

        let (created, with_key) = {
            let mut w = plane.write().unwrap();
            let a = w
                .create_node(&["Doc"], props("emb", list(DIM, 1.0)))
                .unwrap();
            let b = w
                .create_node_with_key("doc-2", &["Doc"], props("emb", list(DIM, 9.0)))
                .unwrap();
            w.commit().unwrap();
            (a, b)
        };

        let first = vector_of(&plane, created, "emb").expect("promoted");
        assert_eq!(first.len(), DIM);
        assert_eq!(first[0], 1.0);
        assert_eq!(vector_of(&plane, with_key, "emb").map(|v| v[0]), Some(9.0));
        let hits = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", first, Metric::L2, 1)
            .ids()
            .unwrap();
        assert_eq!(hits, vec![created], "the promoted vector is indexed");
    }

    /// Only where an index names it: another property, and another label,
    /// keep the list the caller sent. The soft schema does not otherwise
    /// guess what a list means.
    #[test]
    fn an_array_no_index_names_is_left_alone() {
        let db = indexed_plane();
        let plane = db.plane("startup").unwrap();

        let (other_prop, other_label) = {
            let mut w = plane.write().unwrap();
            let a = w
                .create_node(&["Doc"], props("scores", list(DIM, 1.0)))
                .unwrap();
            let b = w
                .create_node(&["Note"], props("emb", list(DIM, 1.0)))
                .unwrap();
            w.commit().unwrap();
            (a, b)
        };

        assert_eq!(vector_of(&plane, other_prop, "scores"), None);
        assert_eq!(vector_of(&plane, other_label, "emb"), None);
    }

    /// Width is the only evidence there is, so a short array is not read as
    /// an embedding — no model emits three dimensions, while three numbers
    /// under a property is ordinary data. It stays a list, and the index it
    /// would have mis-sized stays empty.
    #[test]
    fn a_short_array_is_data_not_an_embedding() {
        let db = indexed_plane();
        let plane = db.plane("startup").unwrap();

        let short = {
            let mut w = plane.write().unwrap();
            let id = w.create_node(&["Doc"], props("emb", list(3, 1.0))).unwrap();
            w.commit().unwrap();
            id
        };

        assert_eq!(vector_of(&plane, short, "emb"), None, "left as a list");
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Empty),
            "and the index was not sized by it"
        );
    }

    /// Except when it is exactly the width the index already holds: a plane
    /// whose embeddings really are 3-wide (a test fixture, a toy model) keeps
    /// working, because then the array matches what is there rather than
    /// being guessed at.
    #[test]
    fn a_short_array_matching_the_index_is_an_embedding() {
        let db = indexed_plane();
        let plane = db.plane("startup").unwrap();

        // Seeded with an explicit vector — `{"$vector": [...]}` on the wire —
        // which is always taken at its word, whatever its width.
        {
            let mut w = plane.write().unwrap();
            w.create_node(
                &["Doc"],
                props("emb", PropDesc::new(PropValue::Vector(vec![1.0, 0.0, 0.0]))),
            )
            .unwrap();
            w.commit().unwrap();
        }
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Uniform(3))
        );

        let matching = {
            let mut w = plane.write().unwrap();
            let id = w.create_node(&["Doc"], props("emb", list(3, 0.0))).unwrap();
            w.commit().unwrap();
            id
        };
        assert_eq!(
            vector_of(&plane, matching, "emb").map(|v| v.len()),
            Some(3),
            "it is one of the vectors this index holds"
        );
    }

    /// An empty array is not an embedding: a 0-wide vector indexes nothing,
    /// so `[]` stays the empty list the caller wrote, and a list with a
    /// string in it is not numeric at all.
    #[test]
    fn an_empty_or_non_numeric_array_is_not_an_embedding() {
        let db = indexed_plane();
        let plane = db.plane("startup").unwrap();

        let mut mixed: Vec<PropValue> = (0..DIM).map(|i| PropValue::Float(i as f64)).collect();
        mixed.push(PropValue::Str("two".into()));
        let (empty, not_numeric) = {
            let mut w = plane.write().unwrap();
            let a = w
                .create_node(
                    &["Doc"],
                    props("emb", PropDesc::new(PropValue::List(Vec::new()))),
                )
                .unwrap();
            let b = w
                .create_node(
                    &["Doc"],
                    props("emb", PropDesc::new(PropValue::List(mixed))),
                )
                .unwrap();
            w.commit().unwrap();
            (a, b)
        };

        assert_eq!(vector_of(&plane, empty, "emb"), None);
        assert_eq!(vector_of(&plane, not_numeric, "emb"), None);
    }

    /// The same promotion on the update paths: one property at a time, and
    /// the bulk path a `digest.write` takes.
    #[test]
    fn set_prop_and_bulk_upsert_promote_too() {
        let db = indexed_plane();
        let plane = db.plane("startup").unwrap();

        let updated = {
            let mut w = plane.write().unwrap();
            let id = w.create_node(&["Doc"], Properties::new()).unwrap();
            w.set_prop(id, "emb", list(DIM, 0.25)).unwrap();
            // A property no index names stays a list here as well.
            w.set_prop(id, "scores", list(DIM, 9.0)).unwrap();
            w.commit().unwrap();
            id
        };
        assert_eq!(vector_of(&plane, updated, "emb").map(|v| v[0]), Some(0.25));
        assert_eq!(vector_of(&plane, updated, "scores"), None);

        {
            let mut w = plane.write().unwrap();
            w.bulk_load(
                vec![BulkNode {
                    external_key: Some("bulk-1"),
                    labels: &["Doc"],
                    props: props("emb", list(DIM, 0.5)),
                }],
                Vec::new(),
            )
            .unwrap();
            w.commit().unwrap();
        }
        let bulk = plane.node_by_key("bulk-1").unwrap().unwrap().id;
        let v = vector_of(&plane, bulk, "emb").expect("promoted");
        assert_eq!(v[0], 0.5);
        let hits = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", v, Metric::L2, 1)
            .ids()
            .unwrap();
        assert_eq!(hits, vec![bulk], "the bulk-promoted vector is indexed");
    }
}

/// The width an index holds is enforced at the write (#123). Accepting a
/// vector the index contradicts left it holding two widths, and a two-width
/// index is exactly what turns the query-side refusal (#112) off for that
/// pair — so the mistake disabled the guard built to catch it.
#[cfg(test)]
mod vector_width_tests {
    use super::*;
    use crate::types::{PropDesc, PropValue};

    fn vector(len: usize) -> Properties {
        let v = (0..len).map(|i| i as f32 / 10.0).collect();
        [("emb".to_string(), PropDesc::new(PropValue::Vector(v)))]
            .into_iter()
            .collect()
    }

    fn numbers(len: usize) -> Properties {
        let items = (0..len)
            .map(|i| PropValue::Float(i as f64 / 10.0))
            .collect();
        [("emb".to_string(), PropDesc::new(PropValue::List(items)))]
            .into_iter()
            .collect()
    }

    /// A plane whose `(Doc, emb)` index holds 16-wide vectors.
    fn sized_plane() -> Database {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
        let mut w = plane.write().unwrap();
        w.create_node(&["Doc"], vector(16)).unwrap();
        w.commit().unwrap();
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Uniform(16))
        );
        db
    }

    /// The message has to carry both widths and the pair: a caller who sent
    /// the wrong embedding cannot otherwise tell which end is wrong.
    fn assert_names_both_widths(err: Error, wrote: usize, held: usize) {
        let msg = err.to_string();
        assert!(matches!(err, Error::InvalidArgument(_)), "{msg}");
        for expected in [
            format!("{wrote}-wide"),
            format!("{held}-wide"),
            "(Doc, emb)".to_string(),
        ] {
            assert!(msg.contains(&expected), "{expected:?} missing from {msg:?}");
        }
    }

    #[test]
    fn an_explicit_vector_of_the_wrong_width_is_refused() {
        let db = sized_plane();
        let plane = db.plane("startup").unwrap();

        let err = {
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], vector(8)).unwrap_err()
        };
        assert_names_both_widths(err, 8, 16);

        // Refused, so nothing landed and the index still knows its width —
        // the state the old behaviour destroyed.
        assert_eq!(plane.query().scan_label("Doc").count().unwrap(), 1);
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Uniform(16))
        );
    }

    /// Every write path that reaches an index, not only `node.create`: the
    /// keyed create, the bulk path `digest.write` takes, and `set_prop`.
    #[test]
    fn every_write_path_is_refused_at_the_wrong_width() {
        let db = sized_plane();
        let plane = db.plane("startup").unwrap();
        let mut w = plane.write().unwrap();

        assert_names_both_widths(
            w.create_node_with_key("keyed", &["Doc"], vector(8))
                .unwrap_err(),
            8,
            16,
        );
        let Err(bulk) = w.bulk_upsert(
            vec![BulkNode {
                external_key: Some("bulk"),
                labels: &["Doc"],
                props: vector(8),
            }],
            Vec::new(),
            OnConflict::Error,
        ) else {
            panic!("the bulk path takes the same vectors `node.create` does");
        };
        assert_names_both_widths(bulk, 8, 16);

        let id = w.create_node(&["Doc"], Properties::new()).unwrap();
        let eight = PropDesc::new(PropValue::Vector((0..8).map(|i| i as f32).collect()));
        assert_names_both_widths(w.set_prop(id, "emb", eight).unwrap_err(), 8, 16);
    }

    /// A bare array wide enough to be read as an embedding is promoted and
    /// then refused, naming the width it was promoted to — the honest answer,
    /// since promoting it silently is what sized the index wrong.
    #[test]
    fn a_promoted_array_is_refused_at_the_wrong_width() {
        let db = sized_plane();
        let plane = db.plane("startup").unwrap();
        let mut w = plane.write().unwrap();

        assert_names_both_widths(w.create_node(&["Doc"], numbers(20)).unwrap_err(), 20, 16);

        // A handful of numbers never claimed to be an embedding, so it is
        // stored as the list it is rather than refused.
        w.create_node(&["Doc"], numbers(4)).unwrap();
    }

    /// One transaction is held to its own first width. `decls` is a snapshot
    /// taken when the write opened, so without folding each accepted width
    /// back into it a single batch of five hundred nodes at two widths would
    /// still land whole and leave the index mixed.
    #[test]
    fn a_batch_is_held_to_the_width_of_its_first_vector() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();

        let mut w = plane.write().unwrap();
        let Err(err) = w.bulk_upsert(
            vec![
                BulkNode {
                    external_key: Some("a"),
                    labels: &["Doc"],
                    props: vector(16),
                },
                BulkNode {
                    external_key: Some("b"),
                    labels: &["Doc"],
                    props: vector(8),
                },
            ],
            Vec::new(),
            OnConflict::Error,
        ) else {
            panic!("two widths in one batch is the case this folding exists for");
        };
        drop(w);
        assert_names_both_widths(err, 8, 16);
        assert_eq!(
            plane.query().scan_all().count().unwrap(),
            0,
            "the batch is refused before anything is written"
        );
    }

    /// An index that is already mixed has no one width to contradict, so it
    /// keeps accepting: a plane written before this release is not frozen by
    /// the new rule. Mixed is only reachable the way it is reached here —
    /// declaring the index over data that already disagreed.
    #[test]
    fn an_already_mixed_index_still_accepts() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], vector(16)).unwrap();
            w.create_node(&["Doc"], vector(8)).unwrap();
            w.commit().unwrap();
        }
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Mixed)
        );

        let mut w = plane.write().unwrap();
        w.create_node(&["Doc"], vector(4)).unwrap();
        w.commit().unwrap();
    }

    /// An empty index has no width yet, so the first vector of any width sets
    /// it rather than being refused.
    #[test]
    fn an_empty_index_takes_the_first_width_it_is_given() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
        {
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], vector(7)).unwrap();
            w.commit().unwrap();
        }
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Uniform(7))
        );
    }

    /// The ordering case from #123: the stray write arrives *first*, so there
    /// is no held width to contradict it — and the index then takes 8 as its
    /// truth and refuses the 384-wide production write ever after. A declared
    /// width is the only thing that can be right before the first vector, so
    /// it is the first write that gets refused here.
    #[test]
    fn a_declared_width_refuses_the_very_first_wrong_write() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane
            .ensure_vector_index_of_width("Doc", "emb", Metric::L2, 16)
            .unwrap();

        let mut w = plane.write().unwrap();
        let err = w.create_node(&["Doc"], vector(8)).unwrap_err();
        assert_names_both_widths(err, 8, 16);
        drop(w);

        // And the right one still lands, into an index that never went mixed.
        let mut w = plane.write().unwrap();
        w.create_node(&["Doc"], vector(16)).unwrap();
        w.commit().unwrap();
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Uniform(16))
        );
    }

    /// `plane.indexes` has to separate the two widths: "declared 16-wide and
    /// empty" is what a caller cannot tell from "empty, width unknown" when
    /// only one number is reported.
    #[test]
    fn an_empty_declared_index_reports_the_width_it_will_hold() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane
            .ensure_vector_index_of_width("Doc", "emb", Metric::L2, 16)
            .unwrap();

        let info = plane.vector_index_widths();
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].width, IndexWidth::Empty);
        assert_eq!(info[0].declared, Some(16));
    }

    /// Under the promotion floor a bare array is read as an embedding only
    /// when it is the width the index is held to — and a declaration is that
    /// width before any vector is in it, so the first 4-number array promotes
    /// instead of staying a list until some wider one has set the width.
    #[test]
    fn a_declaration_promotes_a_short_array_of_its_own_width() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane
            .ensure_vector_index_of_width("Doc", "emb", Metric::L2, 4)
            .unwrap();

        let mut w = plane.write().unwrap();
        let id = w.create_node(&["Doc"], numbers(4)).unwrap();
        w.commit().unwrap();

        let stored = plane.node(id).unwrap().unwrap();
        assert!(
            matches!(stored.properties["emb"].value, PropValue::Vector(_)),
            "4 numbers under a 4-wide declaration are that vector"
        );
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Uniform(4))
        );
    }

    /// A re-`ensure` without a width is what every pre-2.34.0 caller sends,
    /// and the width has to survive it — otherwise the first such call
    /// silently disarms the gate.
    #[test]
    fn re_ensuring_without_a_width_keeps_the_declared_one() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane
            .ensure_vector_index_of_width("Doc", "emb", Metric::L2, 16)
            .unwrap();
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();

        assert_eq!(plane.vector_index_widths()[0].declared, Some(16));
        let mut w = plane.write().unwrap();
        assert_names_both_widths(w.create_node(&["Doc"], vector(8)).unwrap_err(), 8, 16);
    }

    /// Reopening a database loads the built index from its sidecar, which
    /// carries the vectors and not the declarations — so the declared width
    /// has to be read back from the KV, or the gate would hold only until
    /// the first restart.
    #[cfg(feature = "native-backend")]
    #[test]
    fn a_reopened_database_still_knows_its_declared_width() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        {
            let db = Database::open(&path).unwrap();
            let plane = db.plane("startup").unwrap();
            plane
                .ensure_vector_index_of_width("Doc", "emb", Metric::L2, 16)
                .unwrap();
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], vector(16)).unwrap();
            w.commit().unwrap();
        }
        let db = Database::open(&path).unwrap();
        let plane = db.plane("startup").unwrap();
        assert_eq!(plane.vector_index_widths()[0].declared, Some(16));
        let mut w = plane.write().unwrap();
        assert_names_both_widths(w.create_node(&["Doc"], vector(8)).unwrap_err(), 8, 16);
    }

    /// Declaring a width the index's own vectors contradict would make its
    /// content unwritable: every write matching what is already indexed
    /// would be refused, which is #123's trap re-created through the
    /// declaration instead of through a stray write.
    #[test]
    fn a_declared_width_the_store_contradicts_is_refused() {
        let db = sized_plane();
        let plane = db.plane("startup").unwrap();

        let err = plane
            .ensure_vector_index_of_width("Doc", "emb", Metric::L2, 8)
            .unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, Error::InvalidArgument(_)), "{msg}");
        assert!(msg.contains("16-wide"), "{msg}");
        assert!(msg.contains("8-wide"), "{msg}");

        // Nothing was declared, so the index is exactly as it was and the
        // writes that match its content still land.
        assert_eq!(plane.vector_index_widths()[0].declared, None);
        let mut w = plane.write().unwrap();
        w.create_node(&["Doc"], vector(16)).unwrap();
        w.commit().unwrap();
    }

    /// The width the store already has is the one a declaration may name —
    /// how a plane vectorized before this release gets its gate.
    #[test]
    fn the_width_the_store_already_holds_can_be_declared() {
        let db = sized_plane();
        let plane = db.plane("startup").unwrap();
        plane
            .ensure_vector_index_of_width("Doc", "emb", Metric::L2, 16)
            .unwrap();
        assert_eq!(plane.vector_index_widths()[0].declared, Some(16));
    }

    /// A pair holding two widths already can hold no declared width at all:
    /// whichever is named, the other half of the data contradicts it.
    #[test]
    fn a_mixed_pair_takes_no_declared_width() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], vector(16)).unwrap();
            w.create_node(&["Doc"], vector(8)).unwrap();
            w.commit().unwrap();
        }
        let err = plane
            .ensure_vector_index_of_width("Doc", "emb", Metric::L2, 16)
            .unwrap_err();
        assert!(err.to_string().contains("more than one width"), "{err}");
    }
}

/// A hit the metric cannot score is not an answer (#124). An index holding
/// two widths ranks the disagreeing vectors at infinity rather than erroring,
/// and those rows reached the caller as `score: null` — occupying slots under
/// `k` that scorable nodes should have had.
#[cfg(test)]
mod vector_score_tests {
    use super::*;
    use crate::types::{PropDesc, PropValue};

    fn emb(values: &[f32]) -> Properties {
        [(
            "emb".to_string(),
            PropDesc::new(PropValue::Vector(values.to_vec())),
        )]
        .into_iter()
        .collect()
    }

    /// A plane whose `(Doc, emb)` index holds both widths: the only way to
    /// reach that state now is to declare the index over data that already
    /// disagreed, which is how every reporter reached it.
    fn mixed_plane() -> Database {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut w = plane.write().unwrap();
            w.create_node_with_key("near", &["Doc"], emb(&[0.0, 0.1]))
                .unwrap();
            w.create_node_with_key("far", &["Doc"], emb(&[0.9, 0.9]))
                .unwrap();
            w.create_node_with_key("wrong", &["Doc"], emb(&[0.0, 0.0, 0.0, 0.0]))
                .unwrap();
            w.commit().unwrap();
        }
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
        assert_eq!(
            plane.vector_index_width("Doc", "emb"),
            Some(IndexWidth::Mixed)
        );
        db
    }

    #[test]
    fn a_hit_the_metric_cannot_score_is_not_returned() {
        let db = mixed_plane();
        let plane = db.plane("startup").unwrap();

        let scored = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", vec![0.0, 0.0], Metric::L2, 3)
            .scored_nodes()
            .unwrap();
        assert_eq!(
            scored.len(),
            2,
            "the 4-wide node cannot rank against a 2-wide query"
        );
        for (_, score) in &scored {
            assert!(
                score.is_some_and(f32::is_finite),
                "every row carries a score a caller can compare: {score:?}"
            );
        }
    }

    /// And it does not cost a slot: asked for two, a caller gets the two
    /// scorable nodes, not one of them beside a row it cannot read.
    #[test]
    fn an_unscorable_hit_takes_no_slot_under_k() {
        let db = mixed_plane();
        let plane = db.plane("startup").unwrap();

        let ids = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", vec![0.0, 0.0], Metric::L2, 2)
            .ids()
            .unwrap();
        let keys: Vec<String> = ids
            .iter()
            .map(|id| {
                plane
                    .node(*id)
                    .unwrap()
                    .unwrap()
                    .external_key
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(keys, vec!["near".to_string(), "far".to_string()]);
    }

    /// A vector whose square is past `f32` is no closer for it, by either path:
    /// it neither ranks first nor costs a slot.
    #[test]
    fn a_vector_the_metric_overflows_on_never_ranks_close() {
        for metric in [Metric::L2, Metric::Cosine, Metric::Dot] {
            for indexed in [false, true] {
                let db = Database::in_memory().unwrap();
                let plane = db.plane("startup").unwrap();
                let mut w = plane.write().unwrap();
                w.create_node(&["Doc"], emb(&[3e38, 3e38])).unwrap();
                w.create_node(&["Doc"], emb(&[f32::NAN, 1.0])).unwrap();
                let near = w.create_node(&["Doc"], emb(&[1.0, 2.0])).unwrap();
                w.commit().unwrap();
                if indexed {
                    plane.ensure_vector_index("Doc", "emb", metric).unwrap();
                }
                let hits = plane
                    .query()
                    .vector_top_k(Some("Doc"), "emb", vec![2.0, 2.0], metric, 1)
                    .ids()
                    .unwrap();
                assert_eq!(hits, vec![near], "{metric:?}, indexed: {indexed}");
            }
        }
    }

    /// Nor does a beam follow it.
    #[test]
    fn a_beam_does_not_follow_a_vector_the_metric_overflows_on() {
        for metric in [Metric::L2, Metric::Cosine, Metric::Dot] {
            let db = Database::in_memory().unwrap();
            let plane = db.plane("startup").unwrap();
            let mut w = plane.write().unwrap();
            let start = w.create_node(&["Seed"], emb(&[0.0, 0.0])).unwrap();
            let mut near = start;
            for v in [[3e38, 3e38], [f32::NAN, 1.0], [1.0, 2.0]] {
                near = w.create_node(&["Doc"], emb(&v)).unwrap();
                w.create_edge(start, near, "TO", Properties::new()).unwrap();
            }
            w.commit().unwrap();
            let hits = plane
                .query()
                .scan_label("Seed")
                .expand_beam(Dir::Out, None, "emb", vec![2.0, 2.0], metric, 1, 1)
                .ids()
                .unwrap();
            assert_eq!(hits, vec![near], "{metric:?}");
        }
    }

    /// Every search takes a `k` no memory could hold, and answers what there is.
    #[test]
    fn any_k_answers_what_there_is() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let mut w = plane.write().unwrap();
        for i in 0..3 {
            let mut props = emb(&[i as f32, 1.0]);
            props.insert("body".into(), PropDesc::new(PropValue::Str("graph".into())));
            w.create_node(&["Doc"], props).unwrap();
        }
        w.commit().unwrap();
        plane
            .ensure_keyword_index("Doc", "body", Language::English)
            .unwrap();
        let q = || vec![0.0, 1.0];
        for indexed in [false, true] {
            if indexed {
                plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
            }
            for k in [u64::MAX, u64::MAX / 3, 1 << 40] {
                let query = || plane.query();
                for found in [
                    query().vector_top_k(Some("Doc"), "emb", q(), Metric::L2, k),
                    query().keyword_top_k("Doc", "body", "graph", k),
                    query()
                        .scan_label("Doc")
                        .frontier_top_k("emb", q(), Metric::L2, k),
                ] {
                    assert_eq!(found.ids().unwrap().len(), 3, "k = {k}");
                }
                let hybrid = plane
                    .hybrid()
                    .label("Doc")
                    .vector("emb", q(), Metric::L2)
                    .keyword("body", "graph")
                    .candidates(k as usize)
                    .k(k as usize);
                assert_eq!(hybrid.run().unwrap().len(), 3, "k = {k}");
            }
        }
    }

    /// The brute-force path has always dropped them, and still does — the
    /// two paths have to agree, which is the whole point of the change.
    #[test]
    fn the_unindexed_path_drops_them_too() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut w = plane.write().unwrap();
            w.create_node(&["Doc"], emb(&[0.0, 0.1])).unwrap();
            w.create_node(&["Doc"], emb(&[0.0, 0.0, 0.0, 0.0])).unwrap();
            w.commit().unwrap();
        }
        // No index declared: the exact fallback answers.
        let scored = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", vec![0.0, 0.0], Metric::L2, 3)
            .scored_nodes()
            .unwrap();
        assert_eq!(scored.len(), 1);
        assert!(scored[0].1.is_some_and(f32::is_finite));
    }

    /// The cache's own question: the nearest, *if* anything is near enough.
    /// At `k = 1` over a plane holding only a far hit, the honest answer is
    /// nothing — not the far hit, which a cache would then serve as though it
    /// were a match (#124).
    #[test]
    fn a_threshold_answers_nothing_rather_than_the_far_hit() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut w = plane.write().unwrap();
            w.create_node_with_key("far", &["Doc"], emb(&[1.0, 0.0]))
                .unwrap();
            w.commit().unwrap();
        }
        plane
            .ensure_vector_index("Doc", "emb", Metric::Cosine)
            .unwrap();

        let query = vec![0.0, 1.0];
        // Orthogonal under cosine: similarity 0, which the floor excludes.
        let kept = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", query.clone(), Metric::Cosine, 1)
            .min_score(0.5)
            .ids()
            .unwrap();
        assert!(kept.is_empty(), "nothing was near enough: {kept:?}");

        // Without the floor the same query answers the far hit, as before.
        let unfiltered = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", query, Metric::Cosine, 1)
            .ids()
            .unwrap();
        assert_eq!(unfiltered.len(), 1);
    }

    /// The threshold is applied before `k` is filled: a near-enough hit is
    /// not displaced out of the window by a nearer one that then fails it.
    /// Asking for one of two, where the nearest is excluded, answers the
    /// other — not an empty page.
    #[test]
    fn a_near_enough_hit_is_not_displaced_by_one_that_fails_the_floor() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut w = plane.write().unwrap();
            // Under L2, similarity falls with distance: 0.0 is nearest.
            w.create_node_with_key("nearest", &["Doc"], emb(&[0.0, 0.0]))
                .unwrap();
            w.create_node_with_key("next", &["Doc"], emb(&[0.5, 0.0]))
                .unwrap();
            w.commit().unwrap();
        }
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();

        let scored = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", vec![0.0, 0.0], Metric::L2, 2)
            .scored_nodes()
            .unwrap();
        let floor = scored[0].1.unwrap();
        // A floor just above the nearest hit's own score excludes it alone.
        let kept = plane
            .query()
            .vector_top_k(Some("Doc"), "emb", vec![0.5, 0.0], Metric::L2, 1)
            .min_score(floor)
            .ids()
            .unwrap();
        let keys: Vec<String> = kept
            .iter()
            .map(|id| {
                plane
                    .node(*id)
                    .unwrap()
                    .unwrap()
                    .external_key
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(keys, vec!["next".to_string()], "the exact match survives");
    }
}
