//! Cache layer (arch/02): the read seam between storage and computation.
//!
//! The executor never touches storage directly — it reads through
//! [`GraphReader`]. Two implementations:
//! - [`UncachedReader`]: a thin pass-through over a storage read transaction —
//!   the always-correct baseline and the oracle for differential tests.
//! - [`CachedReader`] (the query path's default): **per-query** memoization of
//!   decoded `node`/`edge`/`neighbors` results, bound to one snapshot, dropped
//!   at query end. A revisit-heavy traversal decodes each hot record once, not
//!   per visit (measured up to ~3.8× on hot property-rich traversals; a slight
//!   loss on broad low-revisit scans — the benchmark-gated call of arch/02 §5).
//!
//! Behind the per-query reader sits `GraphCache`, the **persistent,
//! cross-query** moka W-TinyLFU cache (arch/02 §3–4) that `CachedReader` uses
//! as its L2. Coherence there is **invalidate-only**: entries are stamped with
//! the [`CommitSeq`] they were read at, and a reader pinned to a snapshot
//! serves an entry only when the stamps match, so any write logically flushes
//! everything older. Nothing is written *into* the cache at commit time — the
//! populating `put_*` calls happen on a read miss, never on the write path.
//!
//! Cacheable reads return `Arc`s, so a cache serves shared clones and the
//! trait signature never changes. Scans return owned `Vec`s — arch/02 §1 lists
//! query/scan results as deliberately *not* cached.

mod store;
pub(crate) use store::GraphCache;

use ahash::AHashMap;
use std::cell::{Cell, RefCell};
use std::sync::Arc;

use crate::error::Result;
use crate::index::VectorRegistry;
use crate::keyword::KeywordRegistry;
use crate::storage::engine::ReadTransaction;
use crate::storage::graph;
use crate::storage::vector::{Hit, IndexWidth, Metric, top_k};
use crate::types::{Dir, EdgeId, EdgeRecord, Neighbor, NodeId, NodeRecord, PlaneId};

/// Monotonic commit sequence number — the version-stamping and invalidation
/// token for cache entries (arch/02 §3), also the web UI's change token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CommitSeq(pub u64);

/// A plane-scoped, read-only view of the graph for the executor (arch/02 §2).
///
/// Bound to a single plane because a query runs in one plane context
/// (arch/03 §1); all ids are interpreted within [`plane`](Self::plane).
pub trait GraphReader {
    fn plane(&self) -> PlaneId;

    fn node(&self, id: NodeId) -> Result<Option<Arc<NodeRecord>>>;
    fn edge(&self, id: EdgeId) -> Result<Option<Arc<EdgeRecord>>>;

    /// 1-hop neighbors of `id` (arch/01 §3); `ty = None` means any edge type.
    fn neighbors(&self, id: NodeId, dir: Dir, ty: Option<&str>) -> Result<Arc<[Neighbor]>>;

    /// All node ids in the plane (`ScanAll` source).
    fn scan_all(&self) -> Result<Vec<NodeId>>;
    /// Node ids carrying `label` (`ScanLabel` source); unknown label ⇒ empty.
    fn scan_label(&self, label: &str) -> Result<Vec<NodeId>>;
    /// Resolve a caller-supplied external key to a node id (`SeekKeys`).
    fn node_id_by_key(&self, key: &str) -> Result<Option<NodeId>>;

    /// Global similarity search for `VectorTopK`: the `k` nodes (optionally
    /// restricted to `label`) closest to `q.query` by their `property`
    /// vector, as `(id, distance)`. Uses a declared HNSW index when one
    /// matches; otherwise exact brute force. The default is the brute-force
    /// path.
    fn vector_search(&self, q: &VectorQuery<'_>) -> Result<Vec<Hit>> {
        brute_force_search(self, q.label, q.property, q.query, q.metric, q.k)
    }

    /// BM25 keyword search for `KeywordTopK` and the hybrid keyword channel:
    /// the `k` best-matching nodes on `(label, property)`, as `(id, score)`,
    /// most-relevant first. Only a *declared* pair is searchable — an
    /// undeclared one yields nothing — but, as with vectors, the declared
    /// index is an accelerator: a reader without the live registry (or one
    /// pinned to a past snapshot the registry cannot describe) computes the
    /// same BM25 exactly from its own snapshot (`snapshot_keyword_search`),
    /// which is also the oracle the indexed path must match.
    fn keyword_search(
        &self,
        label: &str,
        property: &str,
        query: &str,
        k: usize,
    ) -> Result<Vec<(NodeId, f32)>>;
}

/// One similarity search, as the reader is asked for it.
///
/// A params object rather than six arguments: `min_score` is the sixth thing
/// a vector search needs to know, and threading it through two readers and
/// two callers as a positional would put four of them one comma away from a
/// silent mistake.
pub struct VectorQuery<'a> {
    /// Restrict to one label, or search the whole plane.
    pub label: Option<&'a str>,
    pub property: &'a str,
    pub query: &'a [f32],
    pub metric: Metric,
    pub k: usize,
    /// Drop a hit scoring below this, before `k` is filled (#124).
    ///
    /// The comparison is against the score the caller is handed —
    /// [`Metric::similarity_from_distance`] of the hit's distance — so a
    /// threshold means the same thing as the number in the answer, and no
    /// distance scale has to be invented per metric.
    pub min_score: Option<f32>,
}

impl VectorQuery<'_> {
    /// Whether a hit at this distance is near enough to answer with.
    fn near_enough(&self, distance: f32) -> bool {
        self.min_score
            .is_none_or(|floor| self.metric.similarity_from_distance(distance) >= floor)
    }
}

/// Exact similarity search by scanning candidate records — the fallback when
/// no index is declared, and the oracle the index must match. Skips nodes
/// without the vector property and dimension mismatches (non-finite
/// distance), matching the evaluator's total semantics (arch/01 §5).
fn brute_force_search<R: GraphReader + ?Sized>(
    reader: &R,
    label: Option<&str>,
    property: &str,
    query: &[f32],
    metric: Metric,
    k: usize,
) -> Result<Vec<Hit>> {
    let candidates = match label {
        Some(l) => reader.scan_label(l)?,
        None => reader.scan_all()?,
    };
    let mut items: Vec<(u64, f32)> = Vec::new();
    for id in candidates {
        if let Some(node) = reader.node(id)?
            && let Some(crate::types::PropValue::Vector(v)) =
                node.properties.get(property).map(|p| &p.value)
        {
            let d = metric.distance(query, v);
            if d.is_finite() {
                items.push((id.0, d));
            }
        }
    }
    Ok(top_k(items.into_iter(), k))
}

/// Shared `vector_search` body: use a declared index when it covers this exact
/// `(label, property, metric)`; otherwise exact brute force. A `None` label
/// means "whole plane", which per-label indexes can't answer, so that also
/// brute-forces. Both readers delegate here so their behaviour is identical.
#[allow(clippy::too_many_arguments)] // mirrors the GraphReader::vector_search arity it shares
fn indexed_or_brute<R: GraphReader + ?Sized>(
    reader: &R,
    registry: Option<&VectorRegistry>,
    plane: PlaneId,
    label: Option<&str>,
    property: &str,
    query: &[f32],
    metric: Metric,
    k: usize,
) -> Result<Vec<Hit>> {
    if let (Some(reg), Some(l)) = (registry, label)
        && let Some(result) = reg.search(plane, l, property, query, metric, k)
    {
        return result;
    }
    brute_force_search(reader, label, property, query, metric, k)
}

/// The hits whose distance the metric actually produced a number for.
///
/// A vector of a width the query disagrees with ranks at infinity rather than
/// erroring — the engine stays total (arch/01 §5) — and an infinite distance
/// becomes `score: null` on the wire: a row a caller cannot compare against
/// anything, let alone threshold. [`brute_force_search`] has always dropped
/// them; the indexed path has not, so the same plane answered differently
/// depending on whether an index was declared (#124).
fn scorable_hits(hits: Vec<Hit>) -> Vec<Hit> {
    hits.into_iter()
        .filter(|h| h.distance.is_finite())
        .collect()
}

/// [`scorable_hits`], then the hits `q`'s own threshold keeps (#124).
///
/// Both exclusions belong here, inside the `keep` of [`ranked_live`]: a hit
/// that is not an answer must not occupy a slot under `k` — which is the
/// whole difference between a threshold the store applies and one a client
/// applies to the page it was already handed.
fn near_enough_hits(q: &VectorQuery<'_>, hits: Vec<Hit>) -> Vec<Hit> {
    scorable_hits(hits)
        .into_iter()
        .filter(|h| q.near_enough(h.distance))
        .collect()
}

/// Whether a search over this pair can return hits the metric cannot score.
///
/// Only an index holding more than one width can: everything in a uniform
/// index either ranks or is not in it. Knowing this is what keeps the
/// over-fetch off every ordinary query — a dropped hit must not cost a slot
/// under `k`, but paying for that possibility always would.
fn unscorable_possible(
    registry: Option<&VectorRegistry>,
    plane: PlaneId,
    label: Option<&str>,
    property: &str,
) -> bool {
    let (Some(reg), Some(l)) = (registry, label) else {
        return false;
    };
    reg.width(plane, l, property) == Some(IndexWidth::Mixed)
}

/// Ranks with `search`, then drops what the reader cannot see, keeping `k`.
///
/// `search(n)` is asked for ever more candidates while the survivors are
/// short and it still has more to give, so an expired node cannot take a slot
/// from a live one — exclusion before `k`, not after (#114). Without expiry in
/// play this is one call for exactly `k`, as it always was.
fn ranked_live<T>(
    k: usize,
    overfetch: bool,
    mut search: impl FnMut(usize) -> Result<Vec<T>>,
    mut keep: impl FnMut(Vec<T>) -> Result<Vec<T>>,
) -> Result<Vec<T>> {
    let mut want = k;
    loop {
        let candidates = search(want)?;
        let exhausted = candidates.len() < want;
        let mut live = keep(candidates)?;
        if live.len() >= k || !overfetch || exhausted {
            live.truncate(k);
            return Ok(live);
        }
        want = want.saturating_mul(EXPIRY_OVERFETCH);
    }
}

/// Keep only the hits whose node this reader's snapshot can see — present,
/// and carrying `label` when one was asked for (arch/02 §3).
///
/// The registries live outside the snapshot: a writer publishes its KV
/// commit before it takes the registry lock, so for the length of that
/// window an index can name a node the snapshot does not hold (not yet
/// visible, deleted since, relabelled since). (A time-travelling handle
/// does not search the live registries at all — see
/// `with_cache_historical`.) Surfacing such an id would
/// hand the executor a row it cannot decode — a phantom — so the reader
/// drops it here, once, for every terminal that searches an index. The
/// record read is not wasted: the executor decodes the same node next, and
/// finds it in the per-query L1.
fn visible_hits<R: GraphReader + ?Sized, T>(
    reader: &R,
    hits: Vec<T>,
    label: Option<&str>,
    id_of: impl Fn(&T) -> NodeId,
) -> Result<Vec<T>> {
    let mut out = Vec::with_capacity(hits.len());
    for hit in hits {
        let visible = match reader.node(id_of(&hit))? {
            Some(node) => label.is_none_or(|l| node.labels.iter().any(|have| have == l)),
            None => false,
        };
        if visible {
            out.push(hit);
        }
    }
    Ok(out)
}

/// How a reader applies node expiry (`$expires_at`, ROADMAP §4): whether this
/// plane has ever held an expiring node, and the instant every read of this
/// reader is judged against.
///
/// Both are decided once, lazily, and then fixed for the reader's life. Once
/// because the flag is a KV read and the clock is a syscall; fixed because a
/// query that re-read the clock could see a node in one step of a plan and
/// not the next, which no plan is written to survive.
struct Expiry {
    /// `None` until the plane's flag has been read.
    used: Cell<Option<bool>>,
    /// `None` until the clock has been read.
    now: Cell<Option<i64>>,
}

impl Expiry {
    fn new() -> Self {
        Self {
            used: Cell::new(None),
            now: Cell::new(None),
        }
    }

    /// Whether this reader must filter at all. A plane that has never been
    /// written an expiry answers `false` here and pays nothing further.
    fn used(&self, txn: &dyn ReadTransaction, plane: PlaneId) -> Result<bool> {
        if let Some(known) = self.used.get() {
            return Ok(known);
        }
        let used = graph::expiry_used(txn, plane)?;
        self.used.set(Some(used));
        Ok(used)
    }

    /// This reader's instant, read once.
    fn now(&self) -> i64 {
        match self.now.get() {
            Some(now) => now,
            None => {
                let now = crate::api::now_millis();
                self.now.set(Some(now));
                now
            }
        }
    }

    /// Whether `node` is hidden from this reader.
    fn hides(&self, node: &NodeRecord) -> bool {
        node.expired_at(self.now())
    }
}

/// Keeps only the ids whose node this reader can still see — the scan-side
/// counterpart of the `node()` filter.
///
/// Reading a record per id is why [`Expiry::used`] is checked first: a plane
/// with no expiry never reaches this. One that has it pays a record read per
/// scanned id, which the reader's own caches then serve to the executor
/// decoding the same nodes next.
fn live_ids<R: GraphReader + ?Sized>(reader: &R, ids: Vec<NodeId>) -> Result<Vec<NodeId>> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if reader.node(id)?.is_some() {
            out.push(id);
        }
    }
    Ok(out)
}

/// How much wider than `k` to search when expired nodes may be in the index.
///
/// Expiry is applied after the index ranks, so asking for exactly `k` can
/// answer fewer — the issue's complaint is the opposite case, an expired node
/// taking the one slot a live one wanted, so the fix must be to exclude
/// *before* `k` is decided. Over-fetching is how: ask for more, drop the
/// expired, keep the first `k`. Doubling each round rather than guessing at a
/// multiplier, and stopping when the index runs out of candidates.
const EXPIRY_OVERFETCH: usize = 4;

/// Exact BM25 over the reader's own snapshot — the keyword counterpart of
/// [`brute_force_search`]: the fallback when the live registry cannot answer
/// (a time-travelling read, a reader without one) and the oracle the indexed
/// path must match. The language comes from the declaration as the snapshot
/// holds it, or failing that from the live registry (`live`) — an index
/// declared after the pinned point still names the language its documents
/// are analyzed in, and the declaration is an accelerator, not data. An
/// undeclared pair yields nothing, exactly as the indexed path does.
fn snapshot_keyword_search(
    txn: &dyn ReadTransaction,
    plane: PlaneId,
    live: Option<&KeywordRegistry>,
    label: &str,
    property: &str,
    query: &str,
    k: usize,
) -> Result<Vec<(NodeId, f32)>> {
    let declared = graph::list_keyword_indexes(txn)?
        .into_iter()
        .find(|(p, l, prop, _)| *p == plane && l == label && prop == property)
        .map(|(_, _, _, language)| language)
        .or_else(|| {
            live?
                .declared(plane)
                .into_iter()
                .find(|(l, prop, _)| l == label && prop == property)
                .map(|(_, _, language)| language)
        });
    match declared {
        Some(language) => {
            KeywordRegistry::search_snapshot(txn, plane, label, property, language, query, k)
        }
        None => Ok(Vec::new()),
    }
}

/// Pass-through `GraphReader` over a storage read transaction (arch/02 §2).
/// Every read hits storage and decodes fresh — the point of comparison the
/// future cache must beat, and the always-correct baseline for differential
/// tests.
pub struct UncachedReader<'a> {
    txn: &'a dyn ReadTransaction,
    plane: PlaneId,
    /// Declared vector indexes (a read-locked view for the query's lifetime).
    /// `None` ⇒ every vector search takes the exact brute-force path.
    registry: Option<&'a VectorRegistry>,
    /// Node-expiry state for this reader (see [`Expiry`]).
    expiry: Expiry,
}

impl<'a> UncachedReader<'a> {
    pub fn new(txn: &'a dyn ReadTransaction, plane: PlaneId) -> Self {
        Self {
            txn,
            plane,
            registry: None,
            expiry: Expiry::new(),
        }
    }

    /// With access to declared indexes, so `vector_search` can use them.
    pub fn with_registry(
        txn: &'a dyn ReadTransaction,
        plane: PlaneId,
        registry: &'a VectorRegistry,
    ) -> Self {
        Self {
            txn,
            plane,
            registry: Some(registry),
            expiry: Expiry::new(),
        }
    }
}

impl GraphReader for UncachedReader<'_> {
    fn plane(&self) -> PlaneId {
        self.plane
    }

    fn node(&self, id: NodeId) -> Result<Option<Arc<NodeRecord>>> {
        match graph::get_node(self.txn, self.plane, id)? {
            Some(n) if self.expiry.used(self.txn, self.plane)? && self.expiry.hides(&n) => Ok(None),
            other => Ok(other.map(Arc::new)),
        }
    }

    fn edge(&self, id: EdgeId) -> Result<Option<Arc<EdgeRecord>>> {
        Ok(graph::get_edge(self.txn, self.plane, id)?.map(Arc::new))
    }

    fn neighbors(&self, id: NodeId, dir: Dir, ty: Option<&str>) -> Result<Arc<[Neighbor]>> {
        Ok(graph::neighbors(self.txn, self.plane, id, dir, ty)?.into())
    }

    fn scan_all(&self) -> Result<Vec<NodeId>> {
        let ids = graph::scan_all(self.txn, self.plane)?;
        if self.expiry.used(self.txn, self.plane)? {
            return live_ids(self, ids);
        }
        Ok(ids)
    }

    fn scan_label(&self, label: &str) -> Result<Vec<NodeId>> {
        let ids = graph::scan_label(self.txn, self.plane, label)?;
        if self.expiry.used(self.txn, self.plane)? {
            return live_ids(self, ids);
        }
        Ok(ids)
    }

    fn node_id_by_key(&self, key: &str) -> Result<Option<NodeId>> {
        let found = graph::node_id_by_external_key(self.txn, self.plane, key)?;
        // The key stays owned by the expired node until something reclaims
        // it, so this hides the id a *read* resolves to; a write still sees
        // the row it has to overwrite (arch/01 §2).
        match found {
            Some(id) if self.expiry.used(self.txn, self.plane)? => Ok(self.node(id)?.map(|n| n.id)),
            other => Ok(other),
        }
    }

    fn vector_search(&self, q: &VectorQuery<'_>) -> Result<Vec<Hit>> {
        let overfetch = self.expiry.used(self.txn, self.plane)?
            || unscorable_possible(self.registry, self.plane, q.label, q.property)
            || q.min_score.is_some();
        ranked_live(
            q.k,
            overfetch,
            |want| {
                indexed_or_brute(
                    self,
                    self.registry,
                    self.plane,
                    q.label,
                    q.property,
                    q.query,
                    q.metric,
                    want,
                )
            },
            |hits| {
                visible_hits(self, near_enough_hits(q, hits), q.label, |hit| {
                    NodeId(hit.id)
                })
            },
        )
    }

    fn keyword_search(
        &self,
        label: &str,
        property: &str,
        query: &str,
        k: usize,
    ) -> Result<Vec<(NodeId, f32)>> {
        // No live registry here, by design: the oracle computes BM25 from the
        // snapshot alone, so the indexed reader has something exact to match.
        let overfetch = self.expiry.used(self.txn, self.plane)?;
        ranked_live(
            k,
            overfetch,
            |want| {
                snapshot_keyword_search(self.txn, self.plane, None, label, property, query, want)
            },
            |hits| visible_hits(self, hits, Some(label), |hit| hit.0),
        )
    }
}

/// Per-query memoizing [`GraphReader`] (arch/02): decoded `node`/`edge`/
/// `neighbors` results are cached for the life of one query, so a multi-hop
/// traversal that revisits a node decodes it once, not once per visit. Bound
/// to a single storage snapshot (one read txn), so it needs no MVCC
/// invalidation — the whole reader, and its caches, are dropped at query end.
///
/// Scans (`scan_all`/`scan_label`) and key lookups pass through uncached
/// (arch/02 §1: query/scan results are deliberately not cached). Interior
/// mutability (`RefCell`) is safe: query execution is single-threaded.
/// Adjacency cache key: a node's neighbours in a direction, optionally
/// filtered to one edge type.
type AdjKey = (NodeId, Dir, Option<String>);

/// The shared L2 as one reader sees it: the cache, the commit seq its
/// snapshot reads at (what entries are stamped and matched with), and the
/// cache generation captured before that snapshot was opened (what an insert
/// must still match to be accepted — see `store`).
#[derive(Clone, Copy)]
struct L2<'a> {
    cache: &'a GraphCache,
    seq: u64,
    generation: u64,
}

pub struct CachedReader<'a> {
    txn: &'a dyn ReadTransaction,
    plane: PlaneId,
    registry: Option<&'a VectorRegistry>,
    /// Declared BM25 indexes (a read-locked view for the query's lifetime).
    /// `None` ⇒ `keyword_search` yields nothing — there is no unindexed path.
    keywords: Option<&'a KeywordRegistry>,
    /// Optional shared cross-query L2 (arch/02 §3). `None` ⇒ pure per-query
    /// (L1 only) — used by tests and the differential oracle.
    l2: Option<L2<'a>>,
    /// This reader pins a past snapshot (AS OF) that the keyword registry
    /// (built from the latest commit) does not describe, so `keyword_search`
    /// computes BM25 from the snapshot itself instead of the live postings.
    historical: bool,
    // Per-query L1: fast intra-query hits and negative caching. Bound to this
    // reader's snapshot, dropped at query end.
    nodes: RefCell<AHashMap<NodeId, Option<Arc<NodeRecord>>>>,
    edges: RefCell<AHashMap<EdgeId, Option<Arc<EdgeRecord>>>>,
    adjacency: RefCell<AHashMap<AdjKey, Arc<[Neighbor]>>>,
    /// Node-expiry state for this reader (see [`Expiry`]).
    expiry: Expiry,
}

impl<'a> CachedReader<'a> {
    pub fn new(txn: &'a dyn ReadTransaction, plane: PlaneId) -> Self {
        Self::build(txn, plane, None, None)
    }

    pub fn with_registry(
        txn: &'a dyn ReadTransaction,
        plane: PlaneId,
        registry: &'a VectorRegistry,
    ) -> Self {
        Self::build(txn, plane, Some(registry), None)
    }

    /// The full reader used by the query path: per-query L1 plus the shared,
    /// cross-query, seq-stamped L2 (`cache` at snapshot `seq`). `generation`
    /// is the cache's, captured by the caller *before* it opened `txn` — the
    /// L2 refuses an insert from an older generation, which is how a reader
    /// that straddles a restore or replicated batch is kept from stamping
    /// pre-commit data with the seq that commit reused (`store` docs).
    pub(crate) fn with_cache(
        txn: &'a dyn ReadTransaction,
        plane: PlaneId,
        registry: &'a VectorRegistry,
        cache: &'a GraphCache,
        seq: u64,
        generation: u64,
    ) -> Self {
        Self::build(
            txn,
            plane,
            Some(registry),
            Some(L2 {
                cache,
                seq,
                generation,
            }),
        )
    }

    /// Like [`with_cache`](Self::with_cache) but for a time-travel read
    /// (ROADMAP §4): no vector index, so every vector search takes the exact
    /// brute-force path over the pinned snapshot — the live HNSW index is
    /// built from the latest commit and can't answer a past one — and every
    /// keyword search likewise computes BM25 from the pinned snapshot rather
    /// than the live postings (which would match and score on today's text).
    pub(crate) fn with_cache_historical(
        txn: &'a dyn ReadTransaction,
        plane: PlaneId,
        cache: &'a GraphCache,
        seq: u64,
        generation: u64,
    ) -> Self {
        let mut reader = Self::build(
            txn,
            plane,
            None,
            Some(L2 {
                cache,
                seq,
                generation,
            }),
        );
        reader.historical = true;
        reader
    }

    /// Attach the declared keyword indexes, enabling `keyword_search`. Chained
    /// onto a constructor rather than threaded through each one — only the
    /// query path needs it, and the two registries are locked separately.
    pub(crate) fn with_keywords(mut self, keywords: &'a KeywordRegistry) -> Self {
        self.keywords = Some(keywords);
        self
    }

    fn build(
        txn: &'a dyn ReadTransaction,
        plane: PlaneId,
        registry: Option<&'a VectorRegistry>,
        l2: Option<L2<'a>>,
    ) -> Self {
        Self {
            txn,
            plane,
            registry,
            keywords: None,
            l2,
            historical: false,
            nodes: RefCell::new(AHashMap::new()),
            edges: RefCell::new(AHashMap::new()),
            adjacency: RefCell::new(AHashMap::new()),
            expiry: Expiry::new(),
        }
    }
}

impl GraphReader for CachedReader<'_> {
    fn plane(&self) -> PlaneId {
        self.plane
    }

    fn node(&self, id: NodeId) -> Result<Option<Arc<NodeRecord>>> {
        // Expiry is applied to what the caches hand back, never written into
        // them: the L2 outlives this query, and `now` will have moved on by
        // the next one. The record stays whole and the judgement is this
        // reader's (see [`Expiry`]).
        match self.cached_node(id)? {
            Some(n) if self.expiry.used(self.txn, self.plane)? && self.expiry.hides(&n) => Ok(None),
            other => Ok(other),
        }
    }

    fn edge(&self, id: EdgeId) -> Result<Option<Arc<EdgeRecord>>> {
        self.cached_edge(id)
    }

    fn neighbors(&self, id: NodeId, dir: Dir, ty: Option<&str>) -> Result<Arc<[Neighbor]>> {
        let all = self.cached_neighbors(id, dir, ty)?;
        if !self.expiry.used(self.txn, self.plane)? {
            return Ok(all);
        }
        // An edge to an expired node is an edge to nothing a read can see.
        let mut live: Vec<Neighbor> = Vec::with_capacity(all.len());
        for n in all.iter() {
            if self.node(n.node)?.is_some() {
                live.push(*n);
            }
        }
        Ok(live.into())
    }

    fn scan_all(&self) -> Result<Vec<NodeId>> {
        let ids = graph::scan_all(self.txn, self.plane)?;
        if self.expiry.used(self.txn, self.plane)? {
            return live_ids(self, ids);
        }
        Ok(ids)
    }

    fn scan_label(&self, label: &str) -> Result<Vec<NodeId>> {
        let ids = graph::scan_label(self.txn, self.plane, label)?;
        if self.expiry.used(self.txn, self.plane)? {
            return live_ids(self, ids);
        }
        Ok(ids)
    }

    fn node_id_by_key(&self, key: &str) -> Result<Option<NodeId>> {
        let found = graph::node_id_by_external_key(self.txn, self.plane, key)?;
        match found {
            Some(id) if self.expiry.used(self.txn, self.plane)? => Ok(self.node(id)?.map(|n| n.id)),
            other => Ok(other),
        }
    }

    fn vector_search(&self, q: &VectorQuery<'_>) -> Result<Vec<Hit>> {
        let overfetch = self.expiry.used(self.txn, self.plane)?
            || unscorable_possible(self.registry, self.plane, q.label, q.property)
            || q.min_score.is_some();
        ranked_live(
            q.k,
            overfetch,
            |want| {
                indexed_or_brute(
                    self,
                    self.registry,
                    self.plane,
                    q.label,
                    q.property,
                    q.query,
                    q.metric,
                    want,
                )
            },
            |hits| {
                visible_hits(self, near_enough_hits(q, hits), q.label, |hit| {
                    NodeId(hit.id)
                })
            },
        )
    }

    fn keyword_search(
        &self,
        label: &str,
        property: &str,
        query: &str,
        k: usize,
    ) -> Result<Vec<(NodeId, f32)>> {
        // A pinned past snapshot is not what the live postings describe — a
        // node re-texted since would match and score on its latest text, one
        // deleted or relabelled since would be missing — so a historical read
        // computes BM25 from the snapshot, as vector search brute-forces it.
        // A live read asks for exactly `k` unless this plane expires nodes:
        // the only other ids the filter can drop are the skew window's, and a
        // short page there is the honest answer. An expired node taking a
        // slot is not — see [`ranked_live`].
        let overfetch = self.expiry.used(self.txn, self.plane)?;
        let historical = self.historical;
        ranked_live(
            k,
            overfetch,
            |want| {
                if historical {
                    // A pinned past snapshot is not what the live postings
                    // describe — a node re-texted since would match and score
                    // on its latest text, one deleted or relabelled since
                    // would be missing — so a historical read computes BM25
                    // from the snapshot, as vector search brute-forces it.
                    return snapshot_keyword_search(
                        self.txn,
                        self.plane,
                        self.keywords,
                        label,
                        property,
                        query,
                        want,
                    );
                }
                Ok(self
                    .keywords
                    .and_then(|reg| reg.search(self.plane, label, property, query, want))
                    .unwrap_or_default())
            },
            |hits| visible_hits(self, hits, Some(label), |hit| hit.0),
        )
    }
}

impl CachedReader<'_> {
    /// The cached record read — L1, then L2, then storage — with no expiry
    /// applied. [`GraphReader::node`] wraps it.
    fn cached_node(&self, id: NodeId) -> Result<Option<Arc<NodeRecord>>> {
        if let Some(v) = self.nodes.borrow().get(&id) {
            return Ok(v.clone()); // L1 (per-query), including a cached miss
        }
        if let Some(l2) = self.l2
            && let Some(node) = l2.cache.node(self.plane, id.0, l2.seq)
        {
            self.nodes.borrow_mut().insert(id, Some(node.clone()));
            return Ok(Some(node)); // L2 (cross-query, seq-valid)
        }
        let v = graph::get_node(self.txn, self.plane, id)?.map(Arc::new);
        if let (Some(l2), Some(node)) = (self.l2, &v) {
            // only existing records
            l2.cache
                .put_node(l2.generation, self.plane, id.0, l2.seq, node.clone());
        }
        self.nodes.borrow_mut().insert(id, v.clone());
        Ok(v)
    }

    /// As [`Self::cached_node`], for edges. Edges carry no expiry of their
    /// own (#114 is about nodes); one whose endpoint expired is unreachable
    /// through `neighbors`, which filters.
    fn cached_edge(&self, id: EdgeId) -> Result<Option<Arc<EdgeRecord>>> {
        if let Some(v) = self.edges.borrow().get(&id) {
            return Ok(v.clone());
        }
        if let Some(l2) = self.l2
            && let Some(edge) = l2.cache.edge(self.plane, id.0, l2.seq)
        {
            self.edges.borrow_mut().insert(id, Some(edge.clone()));
            return Ok(Some(edge));
        }
        let v = graph::get_edge(self.txn, self.plane, id)?.map(Arc::new);
        if let (Some(l2), Some(edge)) = (self.l2, &v) {
            l2.cache
                .put_edge(l2.generation, self.plane, id.0, l2.seq, edge.clone());
        }
        self.edges.borrow_mut().insert(id, v.clone());
        Ok(v)
    }

    /// As [`Self::cached_node`], for adjacency: the snapshot's own list,
    /// unfiltered, which is what the caches hold.
    fn cached_neighbors(&self, id: NodeId, dir: Dir, ty: Option<&str>) -> Result<Arc<[Neighbor]>> {
        let key = (id, dir, ty.map(str::to_string));
        if let Some(v) = self.adjacency.borrow().get(&key) {
            return Ok(v.clone());
        }
        if let Some(l2) = self.l2
            && let Some(a) = l2.cache.adj(self.plane, id.0, dir, ty, l2.seq)
        {
            self.adjacency.borrow_mut().insert(key, a.clone());
            return Ok(a);
        }
        let a: Arc<[Neighbor]> = graph::neighbors(self.txn, self.plane, id, dir, ty)?.into();
        if let Some(l2) = self.l2 {
            l2.cache
                .put_adj(l2.generation, self.plane, id.0, dir, ty, l2.seq, a.clone());
        }
        self.adjacency.borrow_mut().insert(key, a.clone());
        Ok(a)
    }
}

#[cfg(test)]
mod lean_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute::exec;
    use crate::compute::plan::{LogicalPlan, Source, Step};
    use crate::storage::engine::{StorageEngine, WriteTransaction};
    use crate::storage::memory::MemoryEngine;
    use crate::types::Properties;

    #[test]
    fn uncached_reader_covers_every_graphreader_method() {
        let eng = MemoryEngine::new();
        let (a, b, e);
        {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            a = graph::create_node_with_key(
                &mut txn,
                PlaneId::STARTUP,
                "a",
                &["Person"],
                &Properties::new(),
            )
            .unwrap();
            b = graph::create_node(&mut txn, PlaneId::STARTUP, &["Person"], &Properties::new())
                .unwrap();
            e = graph::create_edge(
                &mut txn,
                PlaneId::STARTUP,
                a,
                b,
                "KNOWS",
                &Properties::new(),
            )
            .unwrap();
            txn.commit().unwrap();
        }
        let txn = eng.begin_read().unwrap();
        let reader = UncachedReader::new(&txn, PlaneId::STARTUP);

        assert_eq!(reader.plane(), PlaneId::STARTUP);

        // node / edge return shared Arcs
        let node = reader.node(a).unwrap().unwrap();
        assert_eq!(node.labels, vec!["Person".to_string()]);
        assert!(reader.node(NodeId(9999)).unwrap().is_none());
        let edge = reader.edge(e).unwrap().unwrap();
        assert_eq!((edge.src, edge.dst, edge.ty.as_str()), (a, b, "KNOWS"));
        assert!(reader.edge(EdgeId(9999)).unwrap().is_none());

        // neighbors as an Arc slice
        let ns = reader.neighbors(a, Dir::Out, Some("KNOWS")).unwrap();
        assert_eq!(ns.len(), 1);
        assert_eq!(ns[0].node, b);

        // scans + key resolution
        assert_eq!(reader.scan_all().unwrap().len(), 2);
        assert_eq!(reader.scan_label("Person").unwrap().len(), 2);
        assert_eq!(reader.node_id_by_key("a").unwrap(), Some(a));
        assert_eq!(reader.node_id_by_key("missing").unwrap(), None);
    }

    #[test]
    fn commit_seq_orders() {
        assert!(CommitSeq(1) < CommitSeq(2));
        assert_eq!(CommitSeq(3), CommitSeq(3));
    }

    // ---- CachedReader ----------------------------------------------------

    /// A deterministic dense random graph in a fresh memory engine; returns it
    /// with a seed whose 3-hop neighbourhood revisits most of the graph.
    fn dense_graph(n: u64, fanout: u64) -> (MemoryEngine, NodeId) {
        let eng = MemoryEngine::new();
        let ids: Vec<NodeId>;
        {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            ids = (0..n)
                .map(|_| {
                    graph::create_node(&mut txn, PlaneId::STARTUP, &["N"], &Properties::new())
                        .unwrap()
                })
                .collect();
            let mut r: u64 = 0x9E37_79B9_7F4A_7C15;
            let mut next = || {
                r ^= r << 13;
                r ^= r >> 7;
                r ^= r << 17;
                r
            };
            for &src in &ids {
                for _ in 0..fanout {
                    let dst = ids[(next() % n) as usize];
                    graph::create_edge(
                        &mut txn,
                        PlaneId::STARTUP,
                        src,
                        dst,
                        "E",
                        &Properties::new(),
                    )
                    .unwrap();
                }
            }
            txn.commit().unwrap();
        }
        (eng, ids[0])
    }

    fn traversal_plan(seed: NodeId) -> LogicalPlan {
        LogicalPlan {
            source: Source::SeekIds(vec![seed]),
            steps: vec![
                Step::ExpandVar {
                    dir: Dir::Out,
                    edge_type: None,
                    min: 1,
                    max: 3,
                },
                Step::Distinct,
            ],
            project: None,
        }
    }

    fn heads(reader: &dyn GraphReader, plan: &LogicalPlan) -> Vec<u64> {
        let mut v: Vec<u64> = exec::execute(plan, reader)
            .unwrap()
            .map(|r| r.unwrap().head.0)
            .collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn cached_matches_uncached() {
        let (eng, seed) = dense_graph(300, 6);
        let txn = eng.begin_read().unwrap();
        let uncached = UncachedReader::new(&txn, PlaneId::STARTUP);
        let cached = CachedReader::new(&txn, PlaneId::STARTUP);

        // Direct reader methods agree (arch/02 §6 differential).
        for id in uncached.scan_all().unwrap() {
            assert_eq!(uncached.node(id).unwrap(), cached.node(id).unwrap());
            for dir in [Dir::Out, Dir::In, Dir::Both] {
                assert_eq!(
                    uncached.neighbors(id, dir, None).unwrap(),
                    cached.neighbors(id, dir, None).unwrap()
                );
            }
        }
        assert_eq!(uncached.scan_all().unwrap(), cached.scan_all().unwrap());

        // A revisit-heavy executor traversal yields identical rows, and
        // re-running through the warmed cache stays correct.
        let plan = traversal_plan(seed);
        assert_eq!(heads(&uncached, &plan), heads(&cached, &plan));
        assert_eq!(heads(&uncached, &plan), heads(&cached, &plan));
    }

    #[test]
    fn l2_shares_decoded_arcs_at_same_seq() {
        use crate::index::VectorRegistry;
        let (eng, seed) = dense_graph(50, 3);
        let txn = eng.begin_read().unwrap();
        let cache = GraphCache::new(1 << 20);
        let reg = VectorRegistry::new();

        // Two independent readers at the same seq: the second's node comes
        // from L2, so it's the *same* decoded Arc — proof of a cross-query hit.
        let g = cache.generation();
        let r1 = CachedReader::with_cache(&txn, PlaneId::STARTUP, &reg, &cache, 7, g);
        let n1 = r1.node(seed).unwrap().unwrap();
        let r2 = CachedReader::with_cache(&txn, PlaneId::STARTUP, &reg, &cache, 7, g);
        let n2 = r2.node(seed).unwrap().unwrap();
        assert!(Arc::ptr_eq(&n1, &n2), "same seq ⇒ L2 hit ⇒ shared Arc");
        assert!(cache.weighted_size() > 0);

        // A reader at a newer seq must NOT get the stale entry: seq mismatch is
        // a miss, so it re-decodes a fresh Arc (snapshot isolation).
        let r3 = CachedReader::with_cache(&txn, PlaneId::STARTUP, &reg, &cache, 8, g);
        let n3 = r3.node(seed).unwrap().unwrap();
        assert!(!Arc::ptr_eq(&n1, &n3), "newer seq ⇒ miss ⇒ fresh decode");
        assert_eq!(*n1, *n3, "same underlying record, just re-decoded");
    }

    #[test]
    fn a_reader_that_straddles_an_invalidation_does_not_populate_the_l2() {
        // The interleaving a restore or replicated batch can produce: a reader
        // captures the generation and opens its snapshot; the foreign-seq
        // commit lands and clears the cache; the reader then decodes from its
        // old snapshot. Its puts carry the old generation, so nothing it read
        // reaches later readers at the seq the commit reused.
        use crate::index::VectorRegistry;
        let (eng, seed) = dense_graph(10, 2);
        let txn = eng.begin_read().unwrap();
        let cache = GraphCache::new(1 << 20);
        let reg = VectorRegistry::new();

        let g = cache.generation();
        let straddler = CachedReader::with_cache(&txn, PlaneId::STARTUP, &reg, &cache, 7, g);
        cache.invalidate_all();
        straddler.node(seed).unwrap().unwrap();
        straddler.neighbors(seed, Dir::Out, None).unwrap();
        assert!(cache.node(PlaneId::STARTUP, seed.0, 7).is_none());
        assert!(
            cache
                .adj(PlaneId::STARTUP, seed.0, Dir::Out, None, 7)
                .is_none()
        );
        assert_eq!(
            cache.weighted_size(),
            0,
            "nothing stale was stamped with seq 7"
        );

        // A reader that captured the generation after the clear populates it.
        let fresh =
            CachedReader::with_cache(&txn, PlaneId::STARTUP, &reg, &cache, 7, cache.generation());
        fresh.node(seed).unwrap().unwrap();
        assert!(cache.node(PlaneId::STARTUP, seed.0, 7).is_some());
    }

    #[test]
    fn index_hits_the_snapshot_cannot_see_are_dropped() {
        // The registries are updated after the KV commit publishes (and are
        // never rolled back to a past snapshot), so an index can name a node
        // a reader's snapshot lacks. Model the window directly: index a
        // node, then delete it in storage without telling the registries.
        use crate::index::VectorRegistry;
        use crate::keyword::KeywordRegistry;
        use crate::text::Language;
        use crate::types::{PropDesc, PropValue};

        let eng = MemoryEngine::new();
        let mut props = Properties::new();
        props.insert(
            "emb".into(),
            PropDesc::new(PropValue::Vector(vec![1.0, 0.0])),
        );
        props.insert(
            "body".into(),
            PropDesc::new(PropValue::Str("graph databases".into())),
        );
        let (kept, phantom) = {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            let kept = graph::create_node(&mut txn, PlaneId::STARTUP, &["Doc"], &props).unwrap();
            let phantom = graph::create_node(&mut txn, PlaneId::STARTUP, &["Doc"], &props).unwrap();
            txn.commit().unwrap();
            (kept, phantom)
        };
        let mut vectors = VectorRegistry::new();
        let mut keywords = KeywordRegistry::new();
        {
            let txn = eng.begin_read().unwrap();
            vectors
                .build_entry(
                    &txn,
                    &graph::VectorDecl {
                        plane: PlaneId::STARTUP,
                        label: "Doc".into(),
                        property: "emb".into(),
                        metric: Metric::Cosine,
                        dim: None,
                    },
                )
                .unwrap();
            keywords
                .build_entry(&txn, PlaneId::STARTUP, "Doc", "body", Language::English)
                .unwrap();
        }
        {
            let mut txn = eng.begin_write().unwrap();
            graph::delete_node(&mut txn, PlaneId::STARTUP, phantom).unwrap();
            txn.commit().unwrap();
        }

        let txn = eng.begin_read().unwrap();
        let cached =
            CachedReader::with_registry(&txn, PlaneId::STARTUP, &vectors).with_keywords(&keywords);
        let ids: Vec<u64> = cached
            .vector_search(&VectorQuery {
                label: Some("Doc"),
                property: "emb",
                query: &[1.0, 0.0],
                metric: Metric::Cosine,
                k: 10,
                min_score: None,
            })
            .unwrap()
            .into_iter()
            .map(|h| h.id)
            .collect();
        assert_eq!(
            ids,
            vec![kept.0],
            "the indexed-but-deleted node is not surfaced"
        );
        let ids: Vec<NodeId> = cached
            .keyword_search("Doc", "body", "graph", 10)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec![kept]);

        let uncached = UncachedReader::with_registry(&txn, PlaneId::STARTUP, &vectors);
        let ids: Vec<u64> = uncached
            .vector_search(&VectorQuery {
                label: Some("Doc"),
                property: "emb",
                query: &[1.0, 0.0],
                metric: Metric::Cosine,
                k: 10,
                min_score: None,
            })
            .unwrap()
            .into_iter()
            .map(|h| h.id)
            .collect();
        assert_eq!(ids, vec![kept.0], "the oracle agrees");
    }

    #[test]
    fn indexed_keyword_search_matches_the_snapshot_oracle() {
        // The uncached reader computes BM25 from the snapshot alone; the
        // cached reader answers from the live registry, kept in step by the
        // same incremental mirroring a commit does. Both must agree exactly —
        // ids, order and scores — after a build and after edits, or the AS OF
        // path (which is the oracle's) and the live path would disagree.
        use crate::keyword::KeywordRegistry;
        use crate::text::Language;
        use crate::types::{PropDesc, PropValue};

        fn body(text: &str) -> Properties {
            let mut p = Properties::new();
            p.insert("body".into(), PropDesc::new(PropValue::Str(text.into())));
            p
        }
        let corpus = [
            "graph databases store nodes and edges",
            "vector search over embeddings",
            "a graph of citations between papers",
            "databases index text with bm25",
            "edges connect nodes in a graph graph graph",
        ];
        let queries = [
            "graph",
            "graph databases",
            "nodes edges",
            "bm25 text",
            "nothing here",
        ];

        let eng = MemoryEngine::new();
        let ids: Vec<NodeId> = {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            graph::declare_keyword_index(
                &mut txn,
                PlaneId::STARTUP,
                "Doc",
                "body",
                Language::English,
            )
            .unwrap();
            let ids = corpus
                .iter()
                .map(|t| {
                    graph::create_node(&mut txn, PlaneId::STARTUP, &["Doc"], &body(t)).unwrap()
                })
                .collect();
            txn.commit().unwrap();
            ids
        };
        let mut keywords = KeywordRegistry::new();
        {
            let txn = eng.begin_read().unwrap();
            keywords.rebuild_from(&txn).unwrap();
        }

        let compare = |keywords: &KeywordRegistry, stage: &str| {
            let txn = eng.begin_read().unwrap();
            let cached = CachedReader::new(&txn, PlaneId::STARTUP).with_keywords(keywords);
            let oracle = UncachedReader::new(&txn, PlaneId::STARTUP);
            for q in queries {
                let live = cached.keyword_search("Doc", "body", q, 3).unwrap();
                let exact = oracle.keyword_search("Doc", "body", q, 3).unwrap();
                assert_eq!(live, exact, "{stage}: {q:?}");
            }
            assert!(
                oracle
                    .keyword_search("Doc", "title", "graph", 3)
                    .unwrap()
                    .is_empty(),
                "an undeclared pair is empty for the oracle too"
            );
            cached.keyword_search("Doc", "body", "graph", 3).unwrap()
        };
        assert_eq!(compare(&keywords, "after build").len(), 3);

        // Edit one document's text and delete another, mirroring both the way
        // a commit does.
        {
            let mut txn = eng.begin_write().unwrap();
            graph::set_node_prop(
                &mut txn,
                PlaneId::STARTUP,
                ids[1],
                "body",
                PropDesc::new(PropValue::Str("graph databases everywhere".into())),
            )
            .unwrap();
            graph::delete_node(&mut txn, PlaneId::STARTUP, ids[4]).unwrap();
            txn.commit().unwrap();
        }
        keywords.upsert(
            PlaneId::STARTUP,
            "Doc",
            "body",
            ids[1],
            "graph databases everywhere",
        );
        keywords.remove_node(ids[4]);
        let hits = compare(&keywords, "after edits");
        assert!(
            hits.iter().any(|(id, _)| *id == ids[1]) && hits.iter().all(|(id, _)| *id != ids[4])
        );
    }

    /// A chunky property map so postcard decode on read is non-trivial — the
    /// per-visit cost arch/02 says a cache should save.
    #[cfg(feature = "redb-backend")]
    fn fat_props() -> Properties {
        use crate::types::{PropDesc, PropValue};
        let mut p = Properties::new();
        for i in 0..12 {
            p.insert(
                format!("field_{i}"),
                PropDesc {
                    description: Some(format!("description of field {i}")),
                    value: PropValue::Str(format!("value-{i}-lorem-ipsum-dolor-sit-amet")),
                },
            );
        }
        p
    }

    #[cfg(feature = "redb-backend")]
    fn build_dense(txn: &mut dyn WriteTransaction, n: u64, fanout: u64) -> NodeId {
        graph::init(txn).unwrap();
        let ids: Vec<NodeId> = (0..n)
            .map(|_| graph::create_node(txn, PlaneId::STARTUP, &["N"], &fat_props()).unwrap())
            .collect();
        let mut r: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            r
        };
        for &src in &ids {
            for _ in 0..fanout {
                let dst = ids[(next() % n) as usize];
                graph::create_edge(txn, PlaneId::STARTUP, src, dst, "E", &Properties::new())
                    .unwrap();
            }
        }
        ids[0]
    }

    /// Sizing measurement (arch/02 §5); not run by default. Run with
    /// `cargo test -p dr-strange-core --lib cache -- --ignored --nocapture`.
    /// Reports both a pure-expansion plan (adjacency reads) and an
    /// expand+filter plan (revisited node-record decodes) on the redb backend,
    /// where reads are B-tree + postcard decode — the case a cache can save.
    #[cfg(feature = "redb-backend")]
    #[test]
    #[ignore]
    fn bench_cached_vs_uncached() {
        use crate::compute::expr::has_label;
        use crate::storage::redb_backend::RedbEngine;
        use std::time::Instant;

        // Two regimes: a small/hot subgraph (deep walks revisit the same nodes
        // heavily — the cache's best case) and a broad one (low revisit — where
        // per-miss overhead can cost more than it saves).
        for (regime, nodes, fanout) in [("hot(150)", 150u64, 10u64), ("broad(3000)", 3000, 10)] {
            let dir = tempfile::tempdir().unwrap();
            let eng = RedbEngine::open(dir.path().join("bench.redb")).unwrap();
            let seed = {
                let mut txn = eng.begin_write().unwrap();
                let s = build_dense(&mut txn, nodes, fanout);
                txn.commit().unwrap();
                s
            };
            let txn = eng.begin_read().unwrap();

            let expand = traversal_plan(seed); // ExpandVar(1,3) + Distinct
            let mut filter = traversal_plan(seed);
            filter.steps.insert(1, Step::Filter(has_label("N"))); // reads node records

            for (name, plan) in [("expand", &expand), ("expand+filter", &filter)] {
                let iters = 100;
                let uncached = UncachedReader::new(&txn, PlaneId::STARTUP);
                let t = Instant::now();
                for _ in 0..iters {
                    let _ = exec::execute(plan, &uncached).unwrap().count();
                }
                let un = t.elapsed().as_secs_f64();

                let t = Instant::now();
                for _ in 0..iters {
                    let cached = CachedReader::new(&txn, PlaneId::STARTUP);
                    let _ = exec::execute(plan, &cached).unwrap().count();
                }
                let ca = t.elapsed().as_secs_f64();

                println!(
                    "{regime:<11} {name:<14} x{iters}: uncached {:>7.1} ms, cached {:>7.1} ms → {:.2}x",
                    un * 1000.0,
                    ca * 1000.0,
                    un / ca
                );
            }
        }
    }
}
