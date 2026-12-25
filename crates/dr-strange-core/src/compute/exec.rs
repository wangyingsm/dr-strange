//! Pull-based iterator executor (arch/03 §3), v0.
//!
//! A plan runs as a chain of iterator adapters over one [`GraphReader`]
//! snapshot. Most steps are lazy — `Limit` short-circuits, so an
//! `expand → filter → limit(10)` pipeline stops after ten matches rather
//! than materializing the whole frontier. Two steps are barriers: `Sort`
//! (obviously) and the source scan (v0 materializes the source id list; the
//! pipeline over it is still lazy — arch/03 §2 "start scalar").
//!
//! Rows follow the linear-pipeline model (arch/03 §2): each row is a current
//! node plus the trail of `(edge, node)` hops taken to reach it. `Filter` and
//! `Sort` address the current node by default — and, through `Expr::At`, any
//! earlier binding, which the trail was already carrying (see
//! [`resolve_bindings`]).

use ahash::{AHashMap, AHashSet};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use crate::cache::{GraphReader, VectorQuery};
use crate::compute::expr::{self, BindingNeed, Expr};
use crate::compute::plan::{
    Agg, AggFunc, Algo, LogicalPlan, NodeRef, ProjExpr, ProjItem, Projection, SortKey, Source,
    Step, TupleSortKey,
};
use crate::compute::{algo, hybrid};
use crate::error::Error;
use crate::error::Result;
use crate::storage::vector::{Metric, top_k};
use crate::types::{Dir, EdgeId, EdgeRecord, NodeId, NodeRecord, PropValue};

/// One hop of a path — `(edge traversed, node reached)` plus a link to the
/// previous hop. Rows that branch from a common prefix *share* that prefix by
/// `Rc`, so extending a path is O(1) (an `Rc` bump) instead of cloning an
/// O(hops) `Vec`. It's an immutable cons-list: the whole path is recovered by
/// walking `prev` (see [`Row::path`]). Confined to one query's executor run,
/// which is single-threaded, so `Rc` (not `Arc`) is the right cost.
#[derive(Debug, PartialEq)]
struct TrailNode {
    edge: EdgeId,
    node: NodeId,
    prev: Option<Rc<TrailNode>>,
}

/// One row of the executor's stream: the current node, the path to it, and an
/// optional similarity **score channel** (arch/03 §2, §4.5) set by the hybrid
/// operators and readable in expressions via `score()`.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub head: NodeId,
    /// The node the row started at — pattern slot 0.
    ///
    /// The trail records hop *destinations* only, so the source is the one
    /// binding it cannot reconstruct. Held as a plain id (8 bytes, no
    /// allocation) because every row needs it the moment a query names an
    /// earlier variable.
    pub origin: NodeId,
    /// Path back to the source as a shared cons-list; `None` at a source.
    /// Private: reach it through [`Row::hops`] / [`Row::path`] so the O(1)-step
    /// representation can change without touching callers.
    trail: Option<Rc<TrailNode>>,
    /// Hop count from the source (== path length). Held as a counter so
    /// [`Row::hops`] is O(1) and never walks the list.
    hops: u32,
    pub score: Option<f32>,
}

impl Row {
    fn start(head: NodeId) -> Self {
        Row {
            head,
            origin: head,
            trail: None,
            hops: 0,
            score: None,
        }
    }

    /// A source row that already carries a score (vector-search seeds).
    fn scored(head: NodeId, score: f32) -> Self {
        Row {
            head,
            origin: head,
            trail: None,
            hops: 0,
            score: Some(score),
        }
    }

    /// Extend the path by one hop; the score channel is inherited so a seed's
    /// similarity survives expansion (arch/03 §4.1). O(1): the new cons-cell
    /// points at the shared prefix rather than copying it.
    fn step(&self, edge: EdgeId, node: NodeId) -> Self {
        Row {
            head: node,
            origin: self.origin,
            trail: Some(Rc::new(TrailNode {
                edge,
                node,
                prev: self.trail.clone(),
            })),
            hops: self.hops + 1,
            score: self.score,
        }
    }

    /// The same row with its score channel replaced (rerank operators).
    fn with_score(mut self, score: f32) -> Self {
        self.score = Some(score);
        self
    }

    /// Hops from the source — the path length. O(1).
    pub fn hops(&self) -> usize {
        self.hops as usize
    }

    /// The full path from the source as `(edge, node)` pairs, in traversal
    /// order. O(hops); allocates, so call it only when a query actually needs
    /// the path (path-returning queries — not yet a surface).
    pub fn path(&self) -> Vec<(EdgeId, NodeId)> {
        let mut out = Vec::with_capacity(self.hops as usize);
        let mut cur = self.trail.as_deref();
        while let Some(node) = cur {
            out.push((node.edge, node.node));
            cur = node.prev.as_deref();
        }
        out.reverse();
        out
    }

    fn ctx<'a>(
        &self,
        node: Option<&'a NodeRecord>,
        bindings: expr::Bindings<'a>,
    ) -> expr::EvalCtx<'a> {
        expr::EvalCtx {
            node,
            score: self.score,
            hops: self.hops as usize,
            bindings,
            ..Default::default()
        }
    }
}

/// One row's bindings, owned so an [`expr::Bindings`] can borrow them for the
/// length of an evaluation. Empty — and free — for a plan that names none.
#[derive(Default)]
struct Resolved {
    nodes: Vec<Option<Arc<NodeRecord>>>,
    edges: Vec<Option<(Arc<EdgeRecord>, Dir)>>,
    last: Option<(Arc<EdgeRecord>, Dir)>,
}

impl Resolved {
    fn view(&self) -> expr::Bindings<'_> {
        expr::Bindings {
            nodes: &self.nodes,
            edges: &self.edges,
            edge: self.last.as_ref().map(|(e, d)| (&**e, *d)),
        }
    }
}

/// Load the bindings `need` asks for out of one row's trail.
///
/// Lookups, not traversal: the trail already holds every hop, so slot 0 is the
/// row's origin, slot *i* the destination of hop *i-1*, and hop *i* the edge
/// between them. Nothing is resolved for a plan that names no binding, which
/// is the overwhelmingly common case.
fn resolve_bindings(reader: &dyn GraphReader, row: &Row, need: &BindingNeed) -> Result<Resolved> {
    let mut out = Resolved::default();
    if !need.any() {
        return Ok(out);
    }
    let path = row.path();
    // Slot 0 is where the row started; every later slot is a hop's destination.
    let node_at = |slot: usize| -> NodeId {
        if slot == 0 {
            row.origin
        } else {
            path[slot - 1].1
        }
    };

    if let Some(max) = need.nodes {
        for slot in 0..=max as usize {
            // A slot past this row's length was never bound — a shorter walk
            // through a variable-length hop, say. `None` reads as `Null`.
            out.nodes.push(match slot <= path.len() {
                true => reader.node(node_at(slot))?,
                false => None,
            });
        }
    }
    if let Some(max) = need.edges {
        for hop in 0..=max as usize {
            out.edges.push(match path.get(hop) {
                Some(&(edge, dst)) => load_edge(reader, edge, node_at(hop), dst)?,
                None => None,
            });
        }
    }
    if need.last_edge
        && let Some(hop) = path.len().checked_sub(1)
    {
        let (edge, dst) = path[hop];
        out.last = load_edge(reader, edge, node_at(hop), dst)?;
    }
    Ok(out)
}

/// One hop's edge plus the direction the row actually walked it: `Out` when
/// the edge runs from the hop's source to its destination, `In` when it runs
/// the other way.
///
/// Deriving it here rather than recording it on every `step` keeps the hot
/// expansion path free of state it almost never needs. The cost is one case
/// the endpoints cannot settle — a self-loop satisfies both readings — which
/// reports `Out`, as [`expr::Expr::EdgeDir`] documents.
fn load_edge(
    reader: &dyn GraphReader,
    edge: EdgeId,
    from: NodeId,
    to: NodeId,
) -> Result<Option<(Arc<EdgeRecord>, Dir)>> {
    Ok(reader.edge(edge)?.map(|e| {
        let dir = if e.src == from && e.dst == to {
            Dir::Out
        } else {
            Dir::In
        };
        (e, dir)
    }))
}

type RowIter<'r> = Box<dyn Iterator<Item = Result<Row>> + 'r>;

/// Rows between deadline checks. A clock read per row is real overhead on a
/// pipeline that moves millions, and the granularity buys nothing: at any
/// plausible per-row cost 1024 rows is well under a millisecond.
const DEADLINE_CHECK_EVERY: u32 = 1024;

/// Stops a pipeline once `deadline` passes, yielding [`Error::Timeout`] and
/// then ending.
///
/// Cooperative and row-paced, so it bounds work that *flows* — expansions,
/// filters, the drain a `Sort` performs internally. It cannot interrupt a
/// single call that is already running: a `scan_all` over a huge plane
/// materializes inside the source (see the module note on barriers), and the
/// graph algorithms in [`super::algo`] iterate without producing rows. Those
/// need their own checks; this bounds the query pipeline, which is what an
/// agent's runaway `MATCH` actually is.
struct Deadlined<'r> {
    inner: RowIter<'r>,
    deadline: Instant,
    since_check: u32,
    tripped: bool,
}

impl Iterator for Deadlined<'_> {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Self::Item> {
        // Once tripped the stream is over: a caller that keeps polling must
        // not get a fresh error every time, nor silently resume.
        if self.tripped {
            return None;
        }
        if self.since_check == 0 || self.since_check >= DEADLINE_CHECK_EVERY {
            self.since_check = 0;
            if Instant::now() >= self.deadline {
                self.tripped = true;
                return Some(Err(Error::Timeout(
                    "query exceeded its time budget; narrow it (add a label, a filter, or LIMIT) \
                     or raise `[server] query_timeout_secs`"
                        .into(),
                )));
            }
        }
        self.since_check += 1;
        self.inner.next()
    }
}

fn deadlined<'r>(iter: RowIter<'r>, deadline: Option<Instant>) -> RowIter<'r> {
    match deadline {
        None => iter,
        Some(deadline) => Box::new(Deadlined {
            inner: iter,
            deadline,
            since_check: 0,
            tripped: false,
        }),
    }
}

/// Builds the row stream for `plan` reading through `reader`. The returned
/// iterator borrows `reader` for its whole lifetime.
pub fn execute<'r>(plan: &LogicalPlan, reader: &'r dyn GraphReader) -> Result<RowIter<'r>> {
    execute_with(plan, reader, None)
}

/// [`execute`], stopping with [`Error::Timeout`] once `deadline` passes.
///
/// The check wraps the source *and* the finished pipeline. Wrapping the source
/// is what makes a barrier step bounded — a `Sort` drains its input before
/// yielding anything, and that drain pulls through the source check.
pub fn execute_with<'r>(
    plan: &LogicalPlan,
    reader: &'r dyn GraphReader,
    deadline: Option<Instant>,
) -> Result<RowIter<'r>> {
    let source: RowIter<'r> = Box::new(source_rows(reader, &plan.source)?.into_iter().map(Ok));
    let mut iter = deadlined(source, deadline);
    // Once per plan, not once per row: which bindings any expression names.
    let need = plan.binding_need();
    for step in &plan.steps {
        iter = apply_step(iter, step, reader, need)?;
    }
    Ok(deadlined(iter, deadline))
}

fn source_rows(reader: &dyn GraphReader, source: &Source) -> Result<Vec<Row>> {
    let ids: Vec<NodeId> = match source {
        Source::ScanAll => reader.scan_all()?,
        Source::ScanLabel(label) => reader.scan_label(label)?,
        Source::SeekIds(ids) => {
            // Keep only ids that actually resolve to a node in this plane, so
            // downstream steps never see a phantom current node.
            let mut out = Vec::new();
            let mut seen = AHashSet::new();
            for &id in ids {
                if seen.insert(id) && reader.node(id)?.is_some() {
                    out.push(id);
                }
            }
            out
        }
        Source::SeekKeys(keys) => {
            let mut out = Vec::new();
            let mut seen = AHashSet::new();
            for key in keys {
                if let Some(id) = reader.node_id_by_key(key)?
                    && seen.insert(id)
                {
                    out.push(id);
                }
            }
            out
        }
        Source::VectorTopK {
            label,
            property,
            query,
            metric,
            k,
            min_score,
        } => {
            // Global similarity search — index-accelerated when a matching
            // index is declared, exact brute force otherwise. The reader
            // decides (arch/01 §5); either way the result is `(id, distance)`.
            let hits = reader.vector_search(&VectorQuery {
                label: label.as_deref(),
                property,
                query,
                metric: *metric,
                k: clamp(*k),
                min_score: *min_score,
            })?;
            return Ok(hits
                .into_iter()
                .map(|hit| {
                    Row::scored(
                        NodeId(hit.id),
                        metric.similarity_from_distance(hit.distance),
                    )
                })
                .collect());
        }
        Source::KeywordTopK {
            label,
            property,
            query,
            k,
        } => {
            // BM25 over the declared keyword index; the relevance score seeds
            // the row's score channel, as a vector seed's similarity does.
            let hits = reader.keyword_search(label, property, query, clamp(*k))?;
            return Ok(hits
                .into_iter()
                .map(|(id, score)| Row::scored(id, score))
                .collect());
        }
        Source::Hybrid(spec) => {
            return Ok(hybrid::run(reader, spec)?
                .into_iter()
                .map(|hit| Row::scored(hit.node, hit.score))
                .collect());
        }
        Source::Algo { label, algo } => {
            return algo_rows(reader, label.as_deref(), algo);
        }
    };
    Ok(ids.into_iter().map(Row::start).collect())
}

/// Run a graph algorithm and turn its result into source rows. Each algorithm
/// puts its per-node result in the score channel; the row *order* is the
/// algorithm's natural one (rank order, community order, path order), which a
/// query can still override with `ORDER BY`.
fn algo_rows(reader: &dyn GraphReader, label: Option<&str>, spec: &Algo) -> Result<Vec<Row>> {
    Ok(match spec {
        Algo::PageRank {
            damping,
            max_iters,
            tolerance,
        } => algo::pagerank(
            reader,
            label,
            algo::PageRankOptions {
                damping: *damping,
                max_iters: *max_iters,
                tolerance: *tolerance,
            },
        )?
        .into_iter()
        .map(|(id, rank)| Row::scored(id, rank as f32))
        .collect(),
        Algo::ConnectedComponents => grouped_rows(algo::connected_components(reader, label)?.0),
        Algo::Louvain {
            max_levels,
            min_gain,
        } => grouped_rows(
            algo::louvain(
                reader,
                label,
                algo::LouvainOptions {
                    max_levels: *max_levels,
                    min_gain: *min_gain,
                },
            )?
            .0,
        ),
        Algo::ShortestPath {
            from,
            to,
            dir,
            weight,
        } => {
            let (Some(src), Some(dst)) = (resolve_ref(reader, from)?, resolve_ref(reader, to)?)
            else {
                return Ok(Vec::new()); // an unknown endpoint yields no path
            };
            let opts = algo::ShortestPathOptions {
                dir: *dir,
                weight: weight.clone(),
            };
            match algo::shortest_path(reader, label, src, dst, &opts)? {
                Some(path) => path
                    .nodes
                    .into_iter()
                    .enumerate()
                    .map(|(i, id)| Row::scored(id, i as f32))
                    .collect(),
                None => Vec::new(),
            }
        }
    })
}

/// Turn `(node, community representative)` pairs into rows grouped by
/// community, scoring each node with a dense 0-based community index assigned
/// in order of first appearance.
fn grouped_rows(assignments: Vec<(NodeId, NodeId)>) -> Vec<Row> {
    let mut index: AHashMap<NodeId, usize> = AHashMap::new();
    let mut rows: Vec<(usize, NodeId)> = Vec::with_capacity(assignments.len());
    for (node, community) in assignments {
        let next = index.len();
        let idx = *index.entry(community).or_insert(next);
        rows.push((idx, node));
    }
    rows.sort_unstable();
    rows.into_iter()
        .map(|(idx, node)| Row::scored(node, idx as f32))
        .collect()
}

/// Resolve a plan's node reference to an id in this plane; `None` when the key
/// (or id) doesn't exist here.
fn resolve_ref(reader: &dyn GraphReader, r: &NodeRef) -> Result<Option<NodeId>> {
    match r {
        NodeRef::Id(id) => Ok(reader.node(*id)?.map(|_| *id)),
        NodeRef::Key(key) => reader.node_id_by_key(key),
    }
}

/// Score `candidates` (a graph frontier) by similarity of their `property`
/// vector to `query`, returning the top-`k` as scored rows. Used by
/// `FrontierTopK` — always exact over the (usually small) frontier, matching
/// arch/03 §4.3's "small frontier ⇒ brute force" guidance.
fn vector_top_k_rows(
    reader: &dyn GraphReader,
    candidates: &[NodeId],
    property: &str,
    query: &[f32],
    metric: Metric,
    k: usize,
) -> Result<Vec<Row>> {
    let mut items: Vec<(u64, f32)> = Vec::new();
    for &id in candidates {
        if let Some(v) = node_vector(reader, id, property)? {
            let d = metric.distance(query, &v);
            // Non-finite distance = dimension mismatch (arch/01 §5); skip it,
            // the same way the evaluator drops incomparable values.
            if d.is_finite() {
                items.push((id.0, d));
            }
        }
    }
    // top_k picks smallest distances; convert distance→similarity for the
    // score channel so higher = closer (arch/03 §4.5).
    Ok(top_k(items.into_iter(), k)
        .into_iter()
        .map(|hit| {
            Row::scored(
                NodeId(hit.id),
                metric.similarity_from_distance(hit.distance),
            )
        })
        .collect())
}

fn apply_step<'r>(
    iter: RowIter<'r>,
    step: &Step,
    reader: &'r dyn GraphReader,
    need: BindingNeed,
) -> Result<RowIter<'r>> {
    Ok(match step {
        Step::Expand { dir, edge_type } => {
            let dir = *dir;
            let ty = edge_type.clone();
            Box::new(iter.flat_map(move |rr| expand_one(reader, rr, dir, ty.as_deref())))
        }
        Step::ExpandVar {
            dir,
            edge_type,
            min,
            max,
        } => {
            let (dir, ty, min, max) = (*dir, edge_type.clone(), *min, *max);
            Box::new(iter.flat_map(move |rr| -> RowIter<'r> {
                match rr {
                    Err(e) => Box::new(std::iter::once(Err(e))),
                    Ok(row) => Box::new(ExpandVar::new(reader, row, dir, ty.clone(), min, max)),
                }
            }))
        }
        Step::Filter(expr) => {
            let pred = expr.clone();
            Box::new(iter.filter_map(move |rr| filter_one(reader, rr, &pred, &need)))
        }
        Step::Skip(n) => Box::new(iter.skip(clamp(*n))),
        Step::Limit(n) => Box::new(iter.take(clamp(*n))),
        Step::Distinct => {
            let mut seen: AHashSet<NodeId> = AHashSet::new();
            Box::new(iter.filter_map(move |rr| match rr {
                Err(e) => Some(Err(e)),
                Ok(row) => seen.insert(row.head).then_some(Ok(row)),
            }))
        }
        // Barrier: drain, sort, re-emit.
        Step::Sort(keys) => Box::new(sort_rows(iter, keys, reader, &need)?.into_iter().map(Ok)),
        // Barrier: rank the whole frontier by similarity, keep top-k.
        Step::FrontierTopK {
            property,
            query,
            metric,
            k,
        } => {
            // The frontier is ranked as a *set* of nodes: a node several
            // walks reach is one candidate holding one of the k slots, and
            // the row it keeps is the first walk that reached it (so the
            // trail is real, not a synthesized trail-less row). Ranking the
            // raw row list instead would let one node fill several slots.
            let mut by_head: ahash::AHashMap<NodeId, Row> = ahash::AHashMap::new();
            let mut ids: Vec<NodeId> = Vec::new();
            for row in drain(iter)? {
                if let std::collections::hash_map::Entry::Vacant(e) = by_head.entry(row.head) {
                    ids.push(row.head);
                    e.insert(row);
                }
            }
            let ranked = vector_top_k_rows(reader, &ids, property, query, *metric, clamp(*k))?;
            // vector_top_k_rows makes fresh scored rows (no trail); re-attach
            // each winner's original trail so path info survives the rerank.
            let out: Vec<Result<Row>> = ranked
                .into_iter()
                .map(|scored| {
                    let score = scored.score.expect("ranked rows are scored");
                    let base = by_head.remove(&scored.head).unwrap_or(scored);
                    Ok(base.with_score(score))
                })
                .collect();
            Box::new(out.into_iter())
        }
        Step::ExpandBeam {
            dir,
            edge_type,
            property,
            query,
            metric,
            width,
            depth,
        } => {
            let frontier = drain(iter)?;
            let out = expand_beam(
                reader,
                frontier,
                *dir,
                edge_type.as_deref(),
                property,
                query,
                *metric,
                *width as usize,
                *depth,
            )?;
            Box::new(out.into_iter().map(Ok))
        }
    })
}

/// A plan's `u64` count as a `usize`, saturating: on a 32-bit target a count
/// above `usize::MAX` means "all of them", never a wrapped small number.
fn clamp(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// Drains a row stream, propagating the first error (used by barrier steps).
fn drain(iter: RowIter<'_>) -> Result<Vec<Row>> {
    iter.collect()
}

/// Similarity-guided beam search (arch/03 §4.4). At each of `depth` steps,
/// expand every frontier row, score each neighbor's `property` against
/// `query`, keep the globally-best `width` as the next frontier, and emit
/// them. Neighbors lacking the vector property score `-inf` (sink out unless
/// the beam is wider than the candidate set). Walk semantics: a node may be
/// revisited across steps; callers add `Distinct`.
#[allow(clippy::too_many_arguments)]
fn expand_beam(
    reader: &dyn GraphReader,
    start: Vec<Row>,
    dir: Dir,
    edge_type: Option<&str>,
    property: &str,
    query: &[f32],
    metric: Metric,
    width: usize,
    depth: u32,
) -> Result<Vec<Row>> {
    let mut emitted: Vec<Row> = Vec::new();
    let mut frontier = start;
    for _ in 0..depth {
        // Score every neighbor of the current frontier.
        let mut candidates: Vec<(f32, Row)> = Vec::new();
        for row in &frontier {
            for n in reader.neighbors(row.head, dir, edge_type)?.iter() {
                let sim = match node_vector(reader, n.node, property)? {
                    Some(v) => metric.similarity(query, &v),
                    None => f32::NEG_INFINITY,
                };
                candidates.push((sim, row.step(n.edge, n.node).with_score(sim)));
            }
        }
        if candidates.is_empty() {
            break;
        }
        // Keep the best `width` by similarity (descending).
        candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        candidates.truncate(width);
        frontier = candidates.into_iter().map(|(_, r)| r).collect();
        emitted.extend(frontier.iter().cloned());
    }
    Ok(emitted)
}

fn expand_one(
    reader: &dyn GraphReader,
    rr: Result<Row>,
    dir: Dir,
    ty: Option<&str>,
) -> Box<dyn Iterator<Item = Result<Row>>> {
    let row = match rr {
        Ok(r) => r,
        Err(e) => return Box::new(std::iter::once(Err(e))),
    };
    match reader.neighbors(row.head, dir, ty) {
        Err(e) => Box::new(std::iter::once(Err(e))),
        // Lazy: `step` is O(1) and the neighbour rows are produced on demand,
        // so a following `Limit` can stop without materialising the whole
        // (possibly high) fan-out of a single node. The iterator owns the
        // shared neighbour slice (`Arc`) and the source `row` and indexes into
        // them — nothing borrows a local, so it can outlive this call.
        Ok(ns) => {
            let len = ns.len();
            Box::new((0..len).map(move |i| {
                let n = &ns[i];
                Ok(row.step(n.edge, n.node))
            }))
        }
    }
}

/// Variable-length expansion, **walk semantics** (arch/03 §8 open question):
/// a node/edge may be revisited; the only bound is depth ∈ `min..=max`. Emits
/// one row per distinct walk. Callers wanting uniqueness add `Distinct`.
///
/// DFS with an explicit stack, pulled one row at a time: the number of walks
/// grows exponentially with `max`, so a start row's expansion is never
/// materialized — a `Limit` downstream stops it after its n rows and the
/// deadline sees rows as they are produced. Preorder, children in reverse
/// neighbour order (the last neighbour pushed is the first popped), exactly
/// the order the eager version produced. A `neighbors` error ends that branch
/// as an `Err` row, emitted right after the row it was expanding, rather than
/// aborting the whole expansion.
struct ExpandVar<'r> {
    reader: &'r dyn GraphReader,
    dir: Dir,
    ty: Option<String>,
    min: u32,
    max: u32,
    stack: Vec<(Row, u32)>,
    /// An expansion error owed to the caller after the row it belongs to.
    pending: Option<Error>,
}

impl<'r> ExpandVar<'r> {
    fn new(
        reader: &'r dyn GraphReader,
        start: Row,
        dir: Dir,
        ty: Option<String>,
        min: u32,
        max: u32,
    ) -> Self {
        ExpandVar {
            reader,
            dir,
            ty,
            min,
            max,
            stack: vec![(start, 0)],
            pending: None,
        }
    }
}

impl Iterator for ExpandVar<'_> {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(e) = self.pending.take() {
            return Some(Err(e));
        }
        loop {
            let (row, depth) = self.stack.pop()?;
            if depth < self.max {
                match self
                    .reader
                    .neighbors(row.head, self.dir, self.ty.as_deref())
                {
                    Err(e) => self.pending = Some(e),
                    Ok(ns) => {
                        for n in ns.iter() {
                            self.stack.push((row.step(n.edge, n.node), depth + 1));
                        }
                    }
                }
            }
            if depth >= self.min && depth <= self.max {
                return Some(Ok(row));
            }
            if let Some(e) = self.pending.take() {
                return Some(Err(e));
            }
        }
    }
}

fn filter_one(
    reader: &dyn GraphReader,
    rr: Result<Row>,
    pred: &Expr,
    need: &BindingNeed,
) -> Option<Result<Row>> {
    let row = match rr {
        Ok(r) => r,
        Err(e) => return Some(Err(e)),
    };
    match matches_pred(reader, &row, pred, need) {
        Err(e) => Some(Err(e)),
        Ok(true) => Some(Ok(row)),
        Ok(false) => None,
    }
}

/// Evaluate `exprs` against one row — the projection primitive, shared by the
/// `select` terminal and (from B1) the plan's projection tail, so a column
/// means the same thing however the query asked for it.
pub fn row_values<'e>(
    reader: &dyn GraphReader,
    row: &Row,
    exprs: impl IntoIterator<Item = &'e Expr>,
    need: &BindingNeed,
) -> Result<Vec<PropValue>> {
    let node = reader.node(row.head)?;
    let bound = resolve_bindings(reader, row, need)?;
    let ctx = row.ctx(node.as_deref(), bound.view());
    Ok(exprs.into_iter().map(|e| expr::eval(e, &ctx)).collect())
}

/// A projected result: the columns a [`Projection`] named and the value rows
/// under them, in the order the tail produced them.
///
/// Every cell is a [`PropValue`], so a surface renders a table without reading
/// the graph again and it serializes as-is over the wire.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<PropValue>>,
}

/// Run `plan` and project its rows into a [`Table`] (arch/03 §2's `Project`).
///
/// Materializes, where [`execute`] streams: `DISTINCT` needs every earlier
/// tuple, `ORDER BY` needs them all, an aggregate is unfinished until its
/// group is, and `skip`/`limit` count what those produced.
///
/// A plan with no projection has no columns, so each row projects to the
/// empty tuple; [`execute`] is what reads their nodes.
///
/// Pulls through the deadline-guarded stream [`execute_with`] builds, so a
/// runaway pipeline trips its budget rather than filling this table.
pub fn execute_table(
    plan: &LogicalPlan,
    reader: &dyn GraphReader,
    deadline: Option<Instant>,
) -> Result<Table> {
    let empty = Projection::default();
    let proj = plan.project.as_ref().unwrap_or(&empty);
    let need = plan.binding_need();
    let rows = execute_with(plan, reader, deadline)?;

    let mut rows = match proj
        .items
        .iter()
        .any(|i| matches!(i.expr, ProjExpr::Agg(_)))
    {
        true => grouped_tuples(reader, rows, proj, &need)?,
        false => row_tuples(reader, rows, proj, &need)?,
    };
    if !proj.order_by.is_empty() {
        rows.sort_by(|a, b| cmp_columns(a, b, &proj.order_by));
    }
    if let Some(skip) = proj.skip {
        rows.drain(..clamp(skip).min(rows.len()));
    }
    if let Some(limit) = proj.limit {
        rows.truncate(clamp(limit));
    }
    Ok(Table {
        columns: proj.items.iter().map(|i| i.name.clone()).collect(),
        rows,
    })
}

/// One tuple per row — the projection that doesn't aggregate.
fn row_tuples(
    reader: &dyn GraphReader,
    rows: RowIter<'_>,
    proj: &Projection,
    need: &BindingNeed,
) -> Result<Vec<Vec<PropValue>>> {
    let exprs = value_exprs(proj);
    let mut out: Vec<Vec<PropValue>> = Vec::new();
    let mut seen: BTreeSet<TupleKey> = BTreeSet::new();
    for r in rows {
        let tuple = row_values(reader, &r?, exprs.iter().copied(), need)?;
        // Cloned only for a tuple that is kept; a duplicate never reaches
        // `out`.
        if proj.distinct && !seen.insert(TupleKey(tuple.clone())) {
            continue;
        }
        out.push(tuple);
    }
    Ok(out)
}

/// One tuple per group — the projection that aggregates.
///
/// The group key is every non-aggregate column (Cypher's implicit `GROUP
/// BY`). No key column at all is one group over the whole stream, so
/// `RETURN count(*)` answers with one number even over no rows.
///
/// Groups come out in first-appearance order, so an upstream `Sort` still
/// steers them; `ORDER BY` on the tail overrides it.
///
/// [`Projection::distinct`] is not applied here: group keys are distinct by
/// construction.
fn grouped_tuples(
    reader: &dyn GraphReader,
    rows: RowIter<'_>,
    proj: &Projection,
    need: &BindingNeed,
) -> Result<Vec<Vec<PropValue>>> {
    let exprs = value_exprs(proj);
    // Where each item reads its per-row value, computed once per plan: an
    // index into the evaluated slice, or `None` for `count(*)`.
    let slots: Vec<Option<usize>> = {
        let mut next = 0;
        proj.items
            .iter()
            .map(|item| match &item.expr {
                ProjExpr::Value(_) | ProjExpr::Agg(Agg { arg: Some(_), .. }) => {
                    next += 1;
                    Some(next - 1)
                }
                ProjExpr::Agg(_) => None,
            })
            .collect()
    };

    let mut groups: Vec<Vec<Acc>> = Vec::new();
    let mut at: BTreeMap<TupleKey, usize> = BTreeMap::new();
    for r in rows {
        let vals = row_values(reader, &r?, exprs.iter().copied(), need)?;
        let key = TupleKey(
            proj.items
                .iter()
                .zip(&slots)
                .filter(|(item, _)| matches!(item.expr, ProjExpr::Value(_)))
                .map(|(_, slot)| vals[slot.expect("a key column reads a value")].clone())
                .collect(),
        );
        let group = match at.get(&key) {
            Some(&i) => i,
            None => {
                groups.push(proj.items.iter().map(Acc::for_item).collect());
                at.insert(key, groups.len() - 1);
                groups.len() - 1
            }
        };
        for ((acc, item), slot) in groups[group].iter_mut().zip(&proj.items).zip(&slots) {
            if matches!(item.expr, ProjExpr::Agg(_)) {
                acc.take(slot.map(|i| &vals[i]));
            }
        }
    }

    // No rows and no key column is still one group: `count(*)` over an empty
    // match is 0, not silence. With a key column there is no key, so no group.
    if groups.is_empty()
        && proj
            .items
            .iter()
            .all(|i| matches!(i.expr, ProjExpr::Agg(_)))
    {
        groups.push(proj.items.iter().map(Acc::for_item).collect());
        at.insert(TupleKey(Vec::new()), 0);
    }

    // `at` holds each key's group index, so walking groups in index order is
    // first-appearance order.
    let mut keyed: Vec<(usize, Vec<PropValue>)> = at.into_iter().map(|(k, i)| (i, k.0)).collect();
    keyed.sort_unstable_by_key(|(i, _)| *i);
    Ok(keyed
        .into_iter()
        .zip(groups)
        .map(|((_, key), accs)| {
            let mut key = key.into_iter();
            accs.into_iter()
                .map(|acc| match acc {
                    Acc::Key => key.next().unwrap_or(PropValue::Null),
                    acc => acc.finish(),
                })
                .collect()
        })
        .collect())
}

/// Every expression a projection evaluates per row, in item order: a key
/// column's or an aggregate's argument. `count(*)` contributes none.
fn value_exprs(proj: &Projection) -> Vec<&Expr> {
    proj.items
        .iter()
        .filter_map(|item| match &item.expr {
            ProjExpr::Value(e) => Some(e),
            ProjExpr::Agg(agg) => agg.arg.as_ref(),
        })
        .collect()
}

/// One column's running state within a group.
///
/// `Key` is the non-aggregate column: it accumulates nothing (the group key
/// holds its value) and is a placeholder that keeps the columns in query
/// order without a second index.
enum Acc {
    Key,
    Count(i64),
    /// Exact while every value is an integer, demoted to `f64` by the first
    /// float, so an integer sum never rounds past 2⁵³. Integers add in 128
    /// bits, which no row count can overflow, so the total is the same in any
    /// row order and `Null` only when the total itself is past `i64`.
    Sum {
        ints: i128,
        floats: f64,
        floated: bool,
    },
    Avg {
        total: f64,
        n: u64,
    },
    Min(Option<PropValue>),
    Max(Option<PropValue>),
    Collect(Vec<PropValue>),
    /// A `DISTINCT` aggregate: the values already folded, around the fold.
    Distinct(BTreeSet<TupleKey>, Box<Acc>),
}

impl Acc {
    fn for_item(item: &ProjItem) -> Acc {
        let ProjExpr::Agg(agg) = &item.expr else {
            return Acc::Key;
        };
        let acc = match agg.func {
            AggFunc::Count => Acc::Count(0),
            AggFunc::Sum => Acc::Sum {
                ints: 0,
                floats: 0.0,
                floated: false,
            },
            AggFunc::Avg => Acc::Avg { total: 0.0, n: 0 },
            AggFunc::Min => Acc::Min(None),
            AggFunc::Max => Acc::Max(None),
            AggFunc::Collect => Acc::Collect(Vec::new()),
        };
        // `count(*)` reads no value, so there is nothing for DISTINCT to be
        // distinct about; it counts rows either way.
        match agg.distinct && agg.arg.is_some() {
            true => Acc::Distinct(BTreeSet::new(), Box::new(acc)),
            false => acc,
        }
    }

    /// Fold one row into this column. `value` is the row's value for the
    /// aggregate's argument, or `None` for `count(*)`.
    ///
    /// Null is skipped, except by `count(*)`, which counts rows.
    fn take(&mut self, value: Option<&PropValue>) {
        if let Acc::Distinct(seen, inner) = self {
            let Some(value) = value else { return };
            if !seen.insert(TupleKey(vec![value.clone()])) {
                return;
            }
            return inner.take(Some(value));
        }
        let value = match value {
            // `count(*)`: no value to read, and the row still counts.
            None => {
                if let Acc::Count(n) = self {
                    *n += 1;
                }
                return;
            }
            Some(PropValue::Null) => return,
            Some(v) => v,
        };
        match self {
            Acc::Key | Acc::Distinct(..) => {}
            Acc::Count(n) => *n += 1,
            Acc::Sum {
                ints,
                floats,
                floated,
            } => match value {
                PropValue::Int(i) => *ints += i128::from(*i),
                PropValue::Float(f) => {
                    *floated = true;
                    *floats += f;
                }
                // Not a number: skipped like a null, so one text-valued node
                // does not cost the sum every other row.
                _ => {}
            },
            Acc::Avg { total, n } => {
                if let Some(x) = numeric(value) {
                    *total += x;
                    *n += 1;
                }
            }
            Acc::Min(best) => {
                if best
                    .as_ref()
                    .is_none_or(|b| expr::total_cmp(value, b).is_lt())
                {
                    *best = Some(value.clone());
                }
            }
            Acc::Max(best) => {
                if best
                    .as_ref()
                    .is_none_or(|b| expr::total_cmp(value, b).is_gt())
                {
                    *best = Some(value.clone());
                }
            }
            Acc::Collect(items) => items.push(value.clone()),
        }
    }

    /// The group's value for this column.
    fn finish(self) -> PropValue {
        match self {
            Acc::Key => PropValue::Null,
            Acc::Count(n) => PropValue::Int(n),
            Acc::Sum {
                ints,
                floats,
                floated,
            } => match floated {
                true => PropValue::Float(ints as f64 + floats),
                false => i64::try_from(ints).map_or(PropValue::Null, PropValue::Int),
            },
            // The mean of nothing is unanswerable; the sum of nothing is 0.
            Acc::Avg { total, n } => match n {
                0 => PropValue::Null,
                n => PropValue::Float(total / n as f64),
            },
            Acc::Min(v) | Acc::Max(v) => v.unwrap_or(PropValue::Null),
            Acc::Collect(items) => PropValue::List(items),
            Acc::Distinct(_, inner) => inner.finish(),
        }
    }
}

/// A value as an `f64` for the numeric folds, or `None` when it isn't one.
fn numeric(value: &PropValue) -> Option<f64> {
    match value {
        PropValue::Int(i) => Some(*i as f64),
        PropValue::Float(f) => Some(*f),
        _ => None,
    }
}

/// A projected tuple used as a set key — what `DISTINCT` and grouping compare
/// by.
///
/// `PropValue` is neither `Hash` nor `Eq` (it holds floats), while
/// [`expr::total_cmp`] is a total order, so tuples live in an ordered set.
/// Two tuples match when every column compares `Equal` under it, which folds
/// `1` and `1.0` together as `=` does.
struct TupleKey(Vec<PropValue>);

impl Ord for TupleKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        for (a, b) in self.0.iter().zip(&other.0) {
            let ord = expr::total_cmp(a, b);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        self.0.len().cmp(&other.0.len())
    }
}

impl PartialOrd for TupleKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for TupleKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for TupleKey {}

/// Order two projected tuples by the tail's keys — [`cmp_keys`] for tuples,
/// addressing columns by index rather than re-evaluating expressions.
///
/// A key naming a column the tuple hasn't got reads as `Null`, so an
/// out-of-range `order_by` sorts rather than fails.
fn cmp_columns(a: &[PropValue], b: &[PropValue], keys: &[TupleSortKey]) -> std::cmp::Ordering {
    const NULL: PropValue = PropValue::Null;
    for key in keys {
        let ord = expr::total_cmp(
            a.get(key.column).unwrap_or(&NULL),
            b.get(key.column).unwrap_or(&NULL),
        );
        let ord = if key.descending { ord.reverse() } else { ord };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    std::cmp::Ordering::Equal
}

/// Whether one row satisfies `pred`: read the current node, resolve whatever
/// bindings the plan names, evaluate. Split out from [`filter_one`] so the two
/// reads can fail with `?` while the caller still decides what a failing row
/// means for the stream.
fn matches_pred(
    reader: &dyn GraphReader,
    row: &Row,
    pred: &Expr,
    need: &BindingNeed,
) -> Result<bool> {
    let node = reader.node(row.head)?;
    let bound = resolve_bindings(reader, row, need)?;
    let ctx = row.ctx(node.as_deref(), bound.view());
    Ok(expr::is_true(&expr::eval(pred, &ctx)))
}

fn sort_rows(
    iter: RowIter<'_>,
    keys: &[SortKey],
    reader: &dyn GraphReader,
    need: &BindingNeed,
) -> Result<Vec<Row>> {
    // Decorate each row with its precomputed key values (one node lookup +
    // eval per row), sort, undecorate — so comparisons don't re-evaluate.
    let mut decorated: Vec<(Vec<PropValue>, Row)> = Vec::new();
    for rr in iter {
        let row = rr?;
        let node = reader.node(row.head)?;
        let bound = resolve_bindings(reader, &row, need)?;
        let ctx = row.ctx(node.as_deref(), bound.view());
        let vals = keys.iter().map(|k| expr::eval(&k.expr, &ctx)).collect();
        decorated.push((vals, row));
    }
    decorated.sort_by(|a, b| cmp_keys(&a.0, &b.0, keys));
    Ok(decorated.into_iter().map(|(_, row)| row).collect())
}

/// Reads the current node's `property` as a vector, or `None` if absent /
/// not a vector — the exact (record-backed) path for hybrid operators.
fn node_vector(reader: &dyn GraphReader, head: NodeId, property: &str) -> Result<Option<Vec<f32>>> {
    let Some(node) = reader.node(head)? else {
        return Ok(None);
    };
    Ok(match node.properties.get(property).map(|p| &p.value) {
        Some(PropValue::Vector(v)) => Some(v.clone()),
        _ => None,
    })
}

fn cmp_keys(a: &[PropValue], b: &[PropValue], keys: &[SortKey]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    for (i, key) in keys.iter().enumerate() {
        // The canonical total order: NaN and mismatched types get a real,
        // consistent position. (`partial_cmp(..).unwrap_or(Equal)` was NOT
        // total — NaN "equal" to floats that order among themselves — and
        // std's sort panics when it detects such a comparator.)
        let ord = expr::total_cmp(&a[i], &b[i]);
        let ord = if key.descending { ord.reverse() } else { ord };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod lean_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::UncachedReader;
    use crate::compute::expr::{at_edge, at_node, edge_dir, edge_type, ep, has_label, p};
    use crate::compute::plan::{Agg, AggFunc, ProjItem, SortKey};
    use crate::storage::engine::{StorageEngine, WriteTransaction};
    use crate::storage::graph;
    use crate::storage::memory::MemoryEngine;
    use crate::types::{PlaneId, PropDesc, Properties};

    fn props(entries: &[(&str, PropValue)]) -> Properties {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), PropDesc::new(v.clone())))
            .collect()
    }

    /// Runs `plan` against a freshly-built graph and returns the head ids.
    fn run(build: impl FnOnce(&mut dyn WriteTransaction), plan: &LogicalPlan) -> Vec<NodeId> {
        let eng = MemoryEngine::new();
        {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            build(&mut txn);
            txn.commit().unwrap();
        }
        let txn = eng.begin_read().unwrap();
        let reader = UncachedReader::new(&txn, PlaneId::STARTUP);
        execute(plan, &reader)
            .unwrap()
            .map(|r| r.unwrap().head)
            .collect()
    }

    /// Runs `plan` through its projection tail and returns the table.
    fn run_table(build: impl FnOnce(&mut dyn WriteTransaction), plan: &LogicalPlan) -> Table {
        let eng = MemoryEngine::new();
        {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            build(&mut txn);
            txn.commit().unwrap();
        }
        let txn = eng.begin_read().unwrap();
        let reader = UncachedReader::new(&txn, PlaneId::STARTUP);
        execute_table(plan, &reader, None).unwrap()
    }

    fn three_years(txn: &mut dyn WriteTransaction) {
        for year in [2021, 2019, 2019] {
            graph::create_node(
                txn,
                PlaneId::STARTUP,
                &["Paper"],
                &props(&[("year", PropValue::Int(year))]),
            )
            .unwrap();
        }
    }

    #[test]
    fn a_plan_without_a_projection_is_all_rows_and_no_columns() {
        // The rows are still there, each projecting to the empty tuple.
        let table = run_table(
            three_years,
            &LogicalPlan::new(Source::ScanLabel("Paper".into())),
        );
        assert!(table.columns.is_empty());
        assert_eq!(table.rows, vec![vec![], vec![], vec![]]);
    }

    #[test]
    fn projection_tail_distinct_orders_and_slices_tuples() {
        let mut plan = LogicalPlan::new(Source::ScanLabel("Paper".into()));
        plan.project = Some(Projection {
            items: vec![ProjItem::value("year", p("year"))],
            distinct: true,
            order_by: vec![TupleSortKey {
                column: 0,
                descending: true,
            }],
            skip: None,
            limit: None,
        });
        // Three rows, two distinct years, newest first.
        let table = run_table(three_years, &plan);
        assert_eq!(table.columns, vec!["year"]);
        assert_eq!(
            table.rows,
            vec![vec![PropValue::Int(2021)], vec![PropValue::Int(2019)]]
        );

        // SKIP/LIMIT count those tuples, after the ordering.
        let proj = plan.project.as_mut().unwrap();
        proj.skip = Some(1);
        proj.limit = Some(5);
        assert_eq!(
            run_table(three_years, &plan).rows,
            vec![vec![PropValue::Int(2019)]]
        );

        // A skip past the end empties the table.
        plan.project.as_mut().unwrap().skip = Some(99);
        assert!(run_table(three_years, &plan).rows.is_empty());
    }

    /// A projection of `items` over a graph of `Paper` nodes.
    fn agg_plan(items: Vec<ProjItem>) -> LogicalPlan {
        let mut plan = LogicalPlan::new(Source::ScanLabel("Paper".into()));
        plan.project = Some(Projection {
            items,
            ..Default::default()
        });
        plan
    }

    /// Papers with the years given, `None` writing no year property at all.
    fn papers(years: Vec<Option<PropValue>>) -> impl FnOnce(&mut dyn WriteTransaction) {
        move |txn| {
            for year in &years {
                let props = match year {
                    Some(v) => props(&[("year", v.clone())]),
                    None => Properties::new(),
                };
                graph::create_node(txn, PlaneId::STARTUP, &["Paper"], &props).unwrap();
            }
        }
    }

    #[test]
    fn aggregates_group_by_every_column_that_is_not_one() {
        // Three papers, two from 2019; `year` is the only non-aggregate
        // column, so it is the group key.
        let plan = agg_plan(vec![
            ProjItem::value("year", p("year")),
            ProjItem::agg("n", Agg::count()),
        ]);
        let table = run_table(three_years, &plan);
        assert_eq!(table.columns, vec!["year", "n"]);
        // First-appearance order: 2021 was written first.
        assert_eq!(
            table.rows,
            vec![
                vec![PropValue::Int(2021), PropValue::Int(1)],
                vec![PropValue::Int(2019), PropValue::Int(2)],
            ]
        );
    }

    #[test]
    fn an_aggregate_with_no_key_column_is_one_group_over_everything() {
        let plan = agg_plan(vec![
            ProjItem::agg("n", Agg::count()),
            ProjItem::agg("sum", Agg::of(AggFunc::Sum, p("year"))),
            ProjItem::agg(
                "distinct_years",
                Agg::of(AggFunc::Count, p("year")).distinct(),
            ),
        ]);
        assert_eq!(
            run_table(three_years, &plan).rows,
            vec![vec![
                PropValue::Int(3),
                PropValue::Int(2021 + 2019 + 2019),
                PropValue::Int(2),
            ]]
        );

        // And over a match that found nothing: 0, not an empty table.
        assert_eq!(
            run_table(|_| {}, &plan).rows,
            vec![vec![
                PropValue::Int(0),
                PropValue::Int(0),
                PropValue::Int(0)
            ]]
        );
    }

    #[test]
    fn a_group_is_what_its_rows_have_not_what_they_lack() {
        // Two papers carry a year, one doesn't, one stored it as text.
        let rows = papers(vec![
            Some(PropValue::Int(2020)),
            None,
            Some(PropValue::Str("2019".into())),
            Some(PropValue::Float(2022.0)),
        ]);
        let plan = agg_plan(vec![
            ProjItem::agg("rows", Agg::count()),
            ProjItem::agg("years", Agg::of(AggFunc::Count, p("year"))),
            ProjItem::agg("sum", Agg::of(AggFunc::Sum, p("year"))),
            ProjItem::agg("avg", Agg::of(AggFunc::Avg, p("year"))),
            ProjItem::agg("min", Agg::of(AggFunc::Min, p("year"))),
            ProjItem::agg("max", Agg::of(AggFunc::Max, p("year"))),
            ProjItem::agg("collected", Agg::of(AggFunc::Collect, p("year"))),
        ]);
        let table = run_table(rows, &plan);
        assert_eq!(
            table.rows[0],
            vec![
                // `count(*)` counts rows, including the one with no year;
                // `count(n.year)` counts the three that have one, text and all.
                PropValue::Int(4),
                PropValue::Int(3),
                // Sum and mean skip the value they cannot read.
                PropValue::Float(2020.0 + 2022.0),
                PropValue::Float(2021.0),
                // Min and max span every non-null value; under the total
                // order a string sorts past every number.
                PropValue::Int(2020),
                PropValue::Str("2019".into()),
                PropValue::List(vec![
                    PropValue::Int(2020),
                    PropValue::Str("2019".into()),
                    PropValue::Float(2022.0),
                ]),
            ]
        );
    }

    #[test]
    fn folds_over_nothing_answer_zero_or_null_and_each_is_the_honest_one() {
        let plan = agg_plan(vec![
            ProjItem::agg("count", Agg::of(AggFunc::Count, p("year"))),
            ProjItem::agg("sum", Agg::of(AggFunc::Sum, p("year"))),
            ProjItem::agg("avg", Agg::of(AggFunc::Avg, p("year"))),
            ProjItem::agg("min", Agg::of(AggFunc::Min, p("year"))),
            ProjItem::agg("max", Agg::of(AggFunc::Max, p("year"))),
            ProjItem::agg("collect", Agg::of(AggFunc::Collect, p("year"))),
        ]);
        // One row with no year: every fold sees nothing.
        assert_eq!(
            run_table(papers(vec![None]), &plan).rows,
            vec![vec![
                PropValue::Int(0),
                PropValue::Int(0),
                // The mean of nothing is unanswerable; the sum is 0.
                PropValue::Null,
                PropValue::Null,
                PropValue::Null,
                PropValue::List(vec![]),
            ]]
        );
    }

    #[test]
    fn a_sum_stays_exact_until_a_float_joins_it() {
        // An f64 accumulator would round past 2⁵³.
        let big = 9_007_199_254_740_993;
        let plan = agg_plan(vec![ProjItem::agg("sum", Agg::of(AggFunc::Sum, p("year")))]);
        assert_eq!(
            run_table(
                papers(vec![Some(PropValue::Int(big)), Some(PropValue::Int(0))]),
                &plan
            )
            .rows,
            vec![vec![PropValue::Int(big)]]
        );
        // One float demotes the whole fold.
        assert_eq!(
            run_table(
                papers(vec![Some(PropValue::Int(1)), Some(PropValue::Float(0.5))]),
                &plan
            )
            .rows,
            vec![vec![PropValue::Float(1.5)]]
        );
    }

    #[test]
    fn an_integer_sum_is_exact_in_any_row_order_and_null_past_i64() {
        let plan = agg_plan(vec![ProjItem::agg("sum", Agg::of(AggFunc::Sum, p("year")))]);
        let sum = |years: &[i64]| {
            let years = years.iter().map(|y| Some(PropValue::Int(*y))).collect();
            run_table(papers(years), &plan).rows[0][0].clone()
        };
        // An intermediate total past i64 does not decide the answer.
        let max = PropValue::Int(i64::MAX);
        assert_eq!(sum(&[i64::MAX, 1, -1]), max);
        assert_eq!(sum(&[i64::MAX, -1, 1]), max);
        assert_eq!(sum(&[1, i64::MAX, -1]), max);
        // A total that is past i64 has no answer.
        assert_eq!(sum(&[i64::MAX, 1]), PropValue::Null);
        assert_eq!(sum(&[i64::MIN, -1]), PropValue::Null);
    }

    #[test]
    fn distinct_inside_an_aggregate_folds_each_value_once() {
        let plan = agg_plan(vec![
            ProjItem::agg("years", Agg::of(AggFunc::Collect, p("year")).distinct()),
            ProjItem::agg("sum", Agg::of(AggFunc::Sum, p("year")).distinct()),
            // `count(*)` reads no value, so DISTINCT says nothing about it.
            ProjItem::agg("rows", Agg::count().distinct()),
        ]);
        assert_eq!(
            run_table(three_years, &plan).rows,
            vec![vec![
                PropValue::List(vec![PropValue::Int(2021), PropValue::Int(2019)]),
                PropValue::Int(2021 + 2019),
                PropValue::Int(3),
            ]]
        );
    }

    /// `-0.0` is `0` and a NaN is a NaN whatever its sign, to `DISTINCT`, to a
    /// group and to `ORDER BY`.
    #[test]
    fn a_zero_and_a_nan_are_one_value_each_whatever_their_sign() {
        let years = |values: &[f64]| {
            papers(
                values
                    .iter()
                    .map(|y| Some(PropValue::Float(*y)))
                    .collect::<Vec<_>>(),
            )
        };
        let counted = agg_plan(vec![
            ProjItem::value("year", p("year")),
            ProjItem::agg("n", Agg::count()),
            ProjItem::agg("d", Agg::of(AggFunc::Count, p("year")).distinct()),
        ]);
        let one = |n| vec![PropValue::Int(n), PropValue::Int(1)];
        let rows = run_table(years(&[-0.0, 0.0]), &counted).rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0][1..], one(2));
        let rows = run_table(years(&[f64::NAN, -f64::NAN]), &counted).rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0][1..], one(2));

        let mut sorted = agg_plan(vec![ProjItem::value("year", p("year"))]);
        let proj = sorted.project.as_mut().unwrap();
        proj.order_by = vec![TupleSortKey {
            column: 0,
            descending: false,
        }];
        let rows = run_table(years(&[-f64::NAN, 1.0, f64::NEG_INFINITY]), &sorted).rows;
        assert_eq!(rows[0][0], PropValue::Float(f64::NEG_INFINITY), "{rows:?}");
        assert_eq!(rows[1][0], PropValue::Float(1.0));
    }

    #[test]
    fn the_tail_orders_and_slices_groups_like_any_other_tuples() {
        let mut plan = agg_plan(vec![
            ProjItem::value("year", p("year")),
            ProjItem::agg("n", Agg::count()),
        ]);
        let proj = plan.project.as_mut().unwrap();
        proj.order_by = vec![TupleSortKey {
            column: 1,
            descending: true,
        }];
        proj.limit = Some(1);
        // Ordered by the aggregate column: the busiest year, not the first.
        assert_eq!(
            run_table(three_years, &plan).rows,
            vec![vec![PropValue::Int(2019), PropValue::Int(2)]]
        );
    }

    #[test]
    fn ordering_by_a_column_that_is_not_there_sorts_rather_than_fails() {
        // An out-of-range column reads Null for every tuple, so the ordering
        // is a no-op.
        let mut plan = LogicalPlan::new(Source::ScanLabel("Paper".into()));
        plan.project = Some(Projection {
            items: vec![ProjItem::value("year", p("year"))],
            order_by: vec![TupleSortKey {
                column: 7,
                descending: false,
            }],
            ..Default::default()
        });
        assert_eq!(run_table(three_years, &plan).rows.len(), 3);
    }

    #[test]
    fn scan_all_and_scan_label() {
        let plan = LogicalPlan::new(Source::ScanLabel("Paper".into()));
        let ids = run(
            |txn| {
                graph::create_node(txn, PlaneId::STARTUP, &["Paper"], &Properties::new()).unwrap();
                graph::create_node(txn, PlaneId::STARTUP, &["Person"], &Properties::new()).unwrap();
                graph::create_node(txn, PlaneId::STARTUP, &["Paper"], &Properties::new()).unwrap();
            },
            &plan,
        );
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn expand_then_filter() {
        // a -CITES-> {b(2020), c(1999)}; scan a, expand, keep year >= 2020
        let mut plan = LogicalPlan::new(Source::ScanLabel("Root".into()));
        plan.push(Step::Expand {
            dir: Dir::Out,
            edge_type: Some("CITES".into()),
        });
        plan.push(Step::Filter(p("year").ge(2020)));

        let ids = run(
            |txn| {
                let a = graph::create_node(txn, PlaneId::STARTUP, &["Root"], &Properties::new())
                    .unwrap();
                let b = graph::create_node(
                    txn,
                    PlaneId::STARTUP,
                    &["Paper"],
                    &props(&[("year", PropValue::Int(2020))]),
                )
                .unwrap();
                let c = graph::create_node(
                    txn,
                    PlaneId::STARTUP,
                    &["Paper"],
                    &props(&[("year", PropValue::Int(1999))]),
                )
                .unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, a, b, "CITES", &Properties::new())
                    .unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, a, c, "CITES", &Properties::new())
                    .unwrap();
            },
            &plan,
        );
        assert_eq!(ids.len(), 1); // only b
    }

    #[test]
    fn limit_short_circuits() {
        let mut plan = LogicalPlan::new(Source::ScanAll);
        plan.push(Step::Limit(3));
        let ids = run(
            |txn| {
                for _ in 0..10 {
                    graph::create_node(txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
                }
            },
            &plan,
        );
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn skip_then_limit() {
        let mut plan = LogicalPlan::new(Source::ScanAll);
        plan.push(Step::Skip(2));
        plan.push(Step::Limit(3));
        let ids = run(
            |txn| {
                for _ in 0..10 {
                    graph::create_node(txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
                }
            },
            &plan,
        );
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn distinct_dedups_by_head() {
        // b is cited by both a1 and a2; expanding from both yields b twice,
        // Distinct collapses it.
        let mut plan = LogicalPlan::new(Source::ScanLabel("Root".into()));
        plan.push(Step::Expand {
            dir: Dir::Out,
            edge_type: Some("CITES".into()),
        });
        plan.push(Step::Distinct);
        let ids = run(
            |txn| {
                let a1 = graph::create_node(txn, PlaneId::STARTUP, &["Root"], &Properties::new())
                    .unwrap();
                let a2 = graph::create_node(txn, PlaneId::STARTUP, &["Root"], &Properties::new())
                    .unwrap();
                let b = graph::create_node(txn, PlaneId::STARTUP, &["Paper"], &Properties::new())
                    .unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, a1, b, "CITES", &Properties::new())
                    .unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, a2, b, "CITES", &Properties::new())
                    .unwrap();
            },
            &plan,
        );
        assert_eq!(ids.len(), 1);
    }

    #[test]
    fn sort_ascending_and_descending() {
        let build = |txn: &mut dyn WriteTransaction| {
            for y in [2010, 1999, 2020] {
                graph::create_node(
                    txn,
                    PlaneId::STARTUP,
                    &["Paper"],
                    &props(&[("year", PropValue::Int(y))]),
                )
                .unwrap();
            }
        };

        let mut asc = LogicalPlan::new(Source::ScanLabel("Paper".into()));
        asc.push(Step::Sort(vec![SortKey {
            expr: p("year"),
            descending: false,
        }]));
        // resolve years by re-reading through a second run is awkward; instead
        // assert the head order corresponds to sorted years via a fresh graph.
        let eng = MemoryEngine::new();
        {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            build(&mut txn);
            txn.commit().unwrap();
        }
        let txn = eng.begin_read().unwrap();
        let reader = UncachedReader::new(&txn, PlaneId::STARTUP);

        let years = |plan: &LogicalPlan| -> Vec<i64> {
            execute(plan, &reader)
                .unwrap()
                .map(|r| {
                    let head = r.unwrap().head;
                    match &reader.node(head).unwrap().unwrap().properties["year"].value {
                        PropValue::Int(y) => *y,
                        _ => panic!(),
                    }
                })
                .collect()
        };
        assert_eq!(years(&asc), vec![1999, 2010, 2020]);

        let mut desc = LogicalPlan::new(Source::ScanLabel("Paper".into()));
        desc.push(Step::Sort(vec![SortKey {
            expr: p("year"),
            descending: true,
        }]));
        assert_eq!(years(&desc), vec![2020, 2010, 1999]);
    }

    /// Soft-schema sort keys: NaN and mixed types must sort deterministically,
    /// not panic. (`partial_cmp(..).unwrap_or(Equal)` was a non-total
    /// comparator — NaN "equal" to floats that order among themselves — which
    /// std's sort detects and panics on.)
    #[test]
    fn sort_with_nan_and_mixed_types_is_total_not_a_panic() {
        let values = [
            PropValue::Float(f64::NAN),
            PropValue::Float(2.0),
            PropValue::Str("s".into()),
            PropValue::Float(1.0),
            PropValue::Null,
            PropValue::Float(f64::NAN),
            PropValue::Int(3),
        ];
        let mut plan = LogicalPlan::new(Source::ScanLabel("X".into()));
        plan.push(Step::Sort(vec![SortKey {
            expr: p("v"),
            descending: false,
        }]));
        let ids = run(
            |txn| {
                for v in &values {
                    graph::create_node(txn, PlaneId::STARTUP, &["X"], &props(&[("v", v.clone())]))
                        .unwrap();
                }
            },
            &plan,
        );
        // All rows survive, in the canonical order: Null, then numbers
        // ascending with NaN past everything, then strings.
        assert_eq!(ids.len(), values.len());
        let rank_of = |id: NodeId| values[(id.0 - 1) as usize].clone();
        let sorted: Vec<PropValue> = ids.into_iter().map(rank_of).collect();
        assert!(matches!(sorted[0], PropValue::Null));
        assert!(matches!(sorted[1], PropValue::Float(f) if f == 1.0));
        assert!(matches!(sorted[2], PropValue::Float(f) if f == 2.0));
        assert!(matches!(sorted[3], PropValue::Int(3)));
        assert!(matches!(sorted[4], PropValue::Float(f) if f.is_nan()));
        assert!(matches!(sorted[5], PropValue::Float(f) if f.is_nan()));
        assert!(matches!(sorted[6], PropValue::Str(_)));
    }

    #[test]
    fn frontier_top_k_ranks_distinct_nodes_and_keeps_each_trail() {
        // a -> t via two edges, a -> u via one; t is closest to the query.
        // The frontier after Expand holds t twice (two walks) and u once.
        // Top-2 must be {t, u} — t must not take both slots — and every
        // emitted row must still carry the walk that reached it.
        let eng = MemoryEngine::new();
        let (a, t, u);
        {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            let emb = |x: f32| props(&[("emb", PropValue::Vector(vec![x, 0.0]))]);
            a = graph::create_node(&mut txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
            t = graph::create_node(&mut txn, PlaneId::STARTUP, &[], &emb(0.0)).unwrap();
            u = graph::create_node(&mut txn, PlaneId::STARTUP, &[], &emb(5.0)).unwrap();
            graph::create_edge(&mut txn, PlaneId::STARTUP, a, t, "N", &Properties::new()).unwrap();
            graph::create_edge(&mut txn, PlaneId::STARTUP, a, t, "N", &Properties::new()).unwrap();
            graph::create_edge(&mut txn, PlaneId::STARTUP, a, u, "N", &Properties::new()).unwrap();
            txn.commit().unwrap();
        }
        let mut plan = LogicalPlan::new(Source::SeekIds(vec![a]));
        plan.push(Step::Expand {
            dir: Dir::Out,
            edge_type: None,
        });
        plan.push(Step::FrontierTopK {
            property: "emb".into(),
            query: vec![0.0, 0.0],
            metric: Metric::L2,
            k: 2,
        });
        let txn = eng.begin_read().unwrap();
        let reader = UncachedReader::new(&txn, PlaneId::STARTUP);
        let rows: Vec<Row> = execute(&plan, &reader)
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let heads: Vec<NodeId> = rows.iter().map(|r| r.head).collect();
        assert_eq!(heads, vec![t, u], "one slot per distinct node, best first");
        for row in &rows {
            assert_eq!(row.hops(), 1, "the winner keeps the walk that reached it");
            assert_eq!(row.origin, a);
            assert_eq!(row.path().last().map(|(_, n)| *n), Some(row.head));
        }
    }

    #[test]
    fn expand_var_is_lazy_so_limit_stops_an_exponential_walk() {
        // A 6-clique has 5^11 ≈ 48M walks of length 12 from one node. Eager
        // expansion would materialize them all before Limit saw a row; lazy
        // expansion yields the first three and stops.
        let eng = MemoryEngine::new();
        let mut ids = Vec::new();
        {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            for _ in 0..6 {
                ids.push(
                    graph::create_node(&mut txn, PlaneId::STARTUP, &[], &Properties::new())
                        .unwrap(),
                );
            }
            for &a in &ids {
                for &b in &ids {
                    if a != b {
                        graph::create_edge(
                            &mut txn,
                            PlaneId::STARTUP,
                            a,
                            b,
                            "N",
                            &Properties::new(),
                        )
                        .unwrap();
                    }
                }
            }
            txn.commit().unwrap();
        }
        let mut plan = LogicalPlan::new(Source::SeekIds(vec![ids[0]]));
        plan.push(Step::ExpandVar {
            dir: Dir::Out,
            edge_type: None,
            min: 1,
            max: 12,
        });
        plan.push(Step::Limit(3));
        let txn = eng.begin_read().unwrap();
        let reader = UncachedReader::new(&txn, PlaneId::STARTUP);
        let started = Instant::now();
        let rows: Vec<Row> = execute(&plan, &reader)
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the walk was materialized before Limit saw a row"
        );
        // Preorder DFS, last neighbour first: the walk goes deeper each row.
        assert_eq!(
            rows.iter().map(|r| r.hops()).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn expand_var_walk_within_depth_bounds() {
        // chain a -> b -> c -> d ; from a, 1..=2 hops reaches b and c.
        let mut plan = LogicalPlan::new(Source::SeekIds(vec![]));
        plan.push(Step::ExpandVar {
            dir: Dir::Out,
            edge_type: None,
            min: 1,
            max: 2,
        });

        let eng = MemoryEngine::new();
        let a;
        {
            let mut txn = eng.begin_write().unwrap();
            graph::init(&mut txn).unwrap();
            a = graph::create_node(&mut txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
            let b =
                graph::create_node(&mut txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
            let c =
                graph::create_node(&mut txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
            let d =
                graph::create_node(&mut txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
            graph::create_edge(&mut txn, PlaneId::STARTUP, a, b, "N", &Properties::new()).unwrap();
            graph::create_edge(&mut txn, PlaneId::STARTUP, b, c, "N", &Properties::new()).unwrap();
            graph::create_edge(&mut txn, PlaneId::STARTUP, c, d, "N", &Properties::new()).unwrap();
            txn.commit().unwrap();
        }
        let plan = {
            let mut plan = LogicalPlan::new(Source::SeekIds(vec![a]));
            plan.push(Step::ExpandVar {
                dir: Dir::Out,
                edge_type: None,
                min: 1,
                max: 2,
            });
            plan
        };
        let txn = eng.begin_read().unwrap();
        let reader = UncachedReader::new(&txn, PlaneId::STARTUP);
        let mut heads: Vec<u64> = execute(&plan, &reader)
            .unwrap()
            .map(|r| r.unwrap().head.0)
            .collect();
        heads.sort_unstable();
        // b and c (1 and 2 hops); d is 3 hops away, excluded
        assert_eq!(heads.len(), 2);
    }

    #[test]
    fn seek_ids_drops_nonexistent() {
        let plan = LogicalPlan::new(Source::SeekIds(vec![NodeId(1), NodeId(9999)]));
        let ids = run(
            |txn| {
                graph::create_node(txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
            },
            &plan,
        );
        assert_eq!(ids, vec![NodeId(1)]);
    }

    #[test]
    fn multi_hop_chain_expand() {
        let mut plan = LogicalPlan::new(Source::ScanLabel("Start".into()));
        plan.push(Step::Expand {
            dir: Dir::Out,
            edge_type: None,
        });
        plan.push(Step::Expand {
            dir: Dir::Out,
            edge_type: None,
        });
        let ids = run(
            |txn| {
                let a = graph::create_node(txn, PlaneId::STARTUP, &["Start"], &Properties::new())
                    .unwrap();
                let b = graph::create_node(txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
                let c = graph::create_node(txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, a, b, "N", &Properties::new()).unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, b, c, "N", &Properties::new()).unwrap();
            },
            &plan,
        );
        assert_eq!(ids, vec![NodeId(3)]); // two hops from a lands on c
    }

    #[test]
    fn filter_by_label() {
        let mut plan = LogicalPlan::new(Source::ScanAll);
        plan.push(Step::Filter(has_label("Keep")));
        let ids = run(
            |txn| {
                graph::create_node(txn, PlaneId::STARTUP, &["Keep"], &Properties::new()).unwrap();
                graph::create_node(txn, PlaneId::STARTUP, &["Drop"], &Properties::new()).unwrap();
                graph::create_node(txn, PlaneId::STARTUP, &["Keep"], &Properties::new()).unwrap();
            },
            &plan,
        );
        assert_eq!(ids.len(), 2);
    }

    // ---- bindings ---------------------------------------------------------

    /// `a -CITES-> {b, c}`, where `a` and `b` share a file and `c` doesn't.
    /// Two nodes' properties in one predicate is the shape the linear pipeline
    /// used to reject outright.
    fn cross_variable_graph(txn: &mut dyn WriteTransaction) {
        let file = |f: &str| props(&[("file", PropValue::Str(f.into()))]);
        let a = graph::create_node(txn, PlaneId::STARTUP, &["Root"], &file("exec.rs")).unwrap();
        let b = graph::create_node(txn, PlaneId::STARTUP, &[], &file("exec.rs")).unwrap();
        let c = graph::create_node(txn, PlaneId::STARTUP, &[], &file("plan.rs")).unwrap();
        graph::create_edge(txn, PlaneId::STARTUP, a, b, "CITES", &Properties::new()).unwrap();
        graph::create_edge(txn, PlaneId::STARTUP, a, c, "CITES", &Properties::new()).unwrap();
    }

    #[test]
    fn a_filter_can_compare_two_pattern_variables() {
        let mut plan = LogicalPlan::new(Source::ScanLabel("Root".into()));
        plan.push(Step::Expand {
            dir: Dir::Out,
            edge_type: Some("CITES".into()),
        });
        // slot 0 is the source `a`; the current node is `b`/`c`.
        plan.push(Step::Filter(at_node(0, p("file")).eq(p("file"))));
        assert_eq!(run(cross_variable_graph, &plan), vec![NodeId(2)]);
    }

    /// The source node is the one binding the trail cannot reconstruct — it
    /// records hop destinations only — so `Row::origin` earns its 8 bytes.
    #[test]
    fn slot_zero_is_the_source_even_after_several_hops() {
        let mut plan = LogicalPlan::new(Source::ScanLabel("Root".into()));
        for _ in 0..2 {
            plan.push(Step::Expand {
                dir: Dir::Out,
                edge_type: None,
            });
        }
        plan.push(Step::Filter(at_node(0, p("name")).eq("a")));
        let ids = run(
            |txn| {
                let name = |n: &str| props(&[("name", PropValue::Str(n.into()))]);
                let a = graph::create_node(txn, PlaneId::STARTUP, &["Root"], &name("a")).unwrap();
                let b = graph::create_node(txn, PlaneId::STARTUP, &[], &name("b")).unwrap();
                let c = graph::create_node(txn, PlaneId::STARTUP, &[], &name("c")).unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, a, b, "N", &Properties::new()).unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, b, c, "N", &Properties::new()).unwrap();
            },
            &plan,
        );
        assert_eq!(ids, vec![NodeId(3)]);
    }

    /// A `Both` expansion walks each edge in whichever direction reaches the
    /// neighbour, and the resolver recovers which one from the endpoints.
    #[test]
    fn edge_terms_see_the_direction_the_row_actually_walked() {
        let build = |txn: &mut dyn WriteTransaction| {
            let mid =
                graph::create_node(txn, PlaneId::STARTUP, &["Mid"], &Properties::new()).unwrap();
            let up = graph::create_node(txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
            let down = graph::create_node(txn, PlaneId::STARTUP, &[], &Properties::new()).unwrap();
            // mid -CALLS-> down, and up -CALLS-> mid
            graph::create_edge(
                txn,
                PlaneId::STARTUP,
                mid,
                down,
                "CALLS",
                &props(&[("weight", PropValue::Int(7))]),
            )
            .unwrap();
            graph::create_edge(txn, PlaneId::STARTUP, up, mid, "CALLS", &Properties::new())
                .unwrap();
        };

        let both = |pred: Expr| {
            let mut plan = LogicalPlan::new(Source::ScanLabel("Mid".into()));
            plan.push(Step::Expand {
                dir: Dir::Both,
                edge_type: None,
            });
            plan.push(Step::Filter(pred));
            plan
        };

        // Out of `mid` is the edge it is the src of — the one reaching `down`.
        assert_eq!(run(build, &both(edge_dir().eq("OUT"))), vec![NodeId(3)]);
        assert_eq!(run(build, &both(edge_dir().eq("IN"))), vec![NodeId(2)]);
        // Type and edge properties come off the same resolved record.
        assert_eq!(run(build, &both(edge_type().eq("CALLS"))).len(), 2);
        assert_eq!(run(build, &both(ep("weight").eq(7))), vec![NodeId(3)]);
        // A hop-qualified term addresses the same single hop here.
        assert_eq!(
            run(build, &both(at_edge(0, edge_dir()).eq("OUT"))),
            vec![NodeId(3)]
        );
    }

    /// Resolution is driven by what the plan names, so a query that reaches
    /// past nothing must ask for nothing.
    #[test]
    fn a_slot_the_row_never_bound_reads_as_null() {
        // Variable-length expansion emits walks of different lengths, so slot
        // 2 is a binding the one-hop rows do not have. It reads Null, like a
        // missing property.
        let mut plan = LogicalPlan::new(Source::ScanLabel("Root".into()));
        plan.push(Step::ExpandVar {
            dir: Dir::Out,
            edge_type: Some("CITES".into()),
            min: 1,
            max: 2,
        });
        plan.push(Step::Filter(at_node(2, p("year")).is_null()));
        let ids = run(
            |txn| {
                let a = graph::create_node(txn, PlaneId::STARTUP, &["Root"], &Properties::new())
                    .unwrap();
                let b = graph::create_node(
                    txn,
                    PlaneId::STARTUP,
                    &["Paper"],
                    &props(&[("year", PropValue::Int(2020))]),
                )
                .unwrap();
                let c = graph::create_node(
                    txn,
                    PlaneId::STARTUP,
                    &["Paper"],
                    &props(&[("year", PropValue::Int(2021))]),
                )
                .unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, a, b, "CITES", &Properties::new())
                    .unwrap();
                graph::create_edge(txn, PlaneId::STARTUP, b, c, "CITES", &Properties::new())
                    .unwrap();
            },
            &plan,
        );
        // The one-hop row (a→b) has no slot 2 and passes; the two-hop row
        // (a→b→c) has one carrying 2021 and does not.
        assert_eq!(ids.len(), 1);
    }

    #[test]
    fn a_plan_without_bindings_resolves_none() {
        let mut plan = LogicalPlan::new(Source::ScanAll);
        plan.push(Step::Filter(p("x").eq(1)));
        assert!(!plan.binding_need().any());

        plan.push(Step::Sort(vec![SortKey {
            expr: at_node(1, p("x")),
            descending: false,
        }]));
        assert_eq!(plan.binding_need().nodes, Some(1));
    }
}
