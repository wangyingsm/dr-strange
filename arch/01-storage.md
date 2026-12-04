# Storage Layer

**Status**: shipped (M0–M5; the native LSM engine has since replaced the
bootstrap KV) · living design notes, begun 2026-07-22

Scope: durable representation of the graph — KV backend abstraction, key
encodings, property serialization, identifiers, vector index persistence,
transactions. Everything above sees graph concepts (planes, nodes, edges,
properties, vectors), never raw KV keys.

The graph is partitioned into **planes** (exclusive namespaces — see
[09-planes.md](09-planes.md)); `plane_id` leads most keys so per-plane scans,
traversals, and drops are contiguous prefix ranges.

## 1. Backend: `StorageEngine` trait

The graph layer is written against a narrow trait so the backend is swappable
(and so a custom engine can replace it in v2 without touching upper layers):

```rust
trait StorageEngine {
    type ReadTxn<'a>: ReadTransaction where Self: 'a;
    type WriteTxn<'a>: WriteTransaction where Self: 'a;

    fn begin_read(&self) -> Result<Self::ReadTxn<'_>>;
    fn begin_write(&self) -> Result<Self::WriteTxn<'_>>;   // single-writer OK in v1
}

trait ReadTransaction {
    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Value>>;
    fn range(&self, table: TableId, range: impl RangeBounds<[u8]>)
        -> Result<impl Iterator<Item = Result<(Key, Value)>>>;
}
// WriteTransaction: ReadTransaction + put/delete/commit/abort.
```

**v1 shipped on [`redb`](https://github.com/cberner/redb)** — pure Rust,
single-file, ACID with MVCC, no C++ build chain, a good fit for the
embedded-first shape. Since 1.5.0 the **hand-rolled LSM engine (`native`) is
the default** and redb is the legacy backend, opt-in behind
`--no-default-features --features redb-backend`. The trait below is what made
that swap contained, exactly as intended.

RocksDB remains a candidate second backend if write-heavy ingest becomes the
bottleneck; the trait exists precisely so that is a contained change. An
in-memory backend (BTreeMap) is also implemented early — it powers fast tests
and property-based testing against a model.

## 2. Identifiers

- Internal node and edge IDs are monotonically allocated `u64`s, **globally
  unique across all planes**, never reused. Global allocation means
  copy/move-between-planes can never collide and a bare ID is unambiguous in
  logs and APIs. Allocation counters persist in the `meta` table, bumped in
  batches to avoid a write per allocation.
- Plane IDs are `u32`s allocated from `meta`; `plane_id = 0` is the default
  plane (`"startup"`). Plane names are unique, stored in the `planes` table.
- An optional `external_key → node_id` table (per plane) supports
  user-supplied stable keys (e.g. entity URIs from an extraction pipeline);
  external keys are also the identity thread for cross-plane entity
  resolution. The key is also carried inline in the node's own record, so
  deleting a node can find (and remove) its `ext_keys` entry without a
  reverse index. **Ownership rule:** within a plane a key belongs to at most
  one live node. Every creation path — `create_node_with_key` and the bulk
  loader alike — refuses a key the plane's `ext_keys` table already maps
  (`Error::Conflict`; the bulk loader also rejects a key repeated within its
  own batch, and writes nothing on failure). Deletion removes the `ext_keys`
  row only if it still points at the node being deleted, so a stale inline
  key can never strip another live node's lookup entry.
- Label names and edge-type names are interned to `u32`s in a dictionary
  table shared across planes; all keys store interned IDs, not strings.
  Dictionaries are small and cached in memory.

## 3. Logical tables and key layout

All integers big-endian so byte-order sorting gives the scan order we need.
`·` denotes concatenation of fixed-width fields.

| Table | Key | Value |
|---|---|---|
| `meta` | well-known keys | format version + magic, ID counters, dictionaries, codec version |
| `planes` | `plane_id` | name + property blob (`Map<String, PropDesc>`) |
| `plane_names` | `name` | `plane_id` |
| `nodes` | `plane_id · node_id` | optional external key + label-id set + property blob |
| `edges` | `plane_id · edge_id` | `src · dst · type_id` + property blob |
| `adj_fwd` | `plane_id · src_id · type_id · dst_id · edge_id` | ∅ |
| `adj_rev` | `plane_id · dst_id · type_id · src_id · edge_id` | ∅ |
| `label_idx` | `plane_id · label_id · node_id` | ∅ |
| `ext_keys` | `plane_id · external_key` | `node_id` |
| `prop_idx` (opt-in) | `plane_id · prop_id · encoded_value · node_id` | ∅ |
| `node_plane` | `node_id` | `plane_id` (reverse lookup: resolve a bare ID) |

Notes:

- **Traversal is a prefix range scan** on `adj_fwd`/`adj_rev`: all
  out-neighbors of a node — optionally restricted to one edge type — are one
  contiguous scan within the node's plane. This is the classic KV-graph
  encoding (Dgraph/JanusGraph family), and is the piece a custom v2 engine
  would replace with a CSR-like layout.
- **Cross-plane edges are rejected here**: `create_edge` verifies src and dst
  resolve in the same plane and errors otherwise (see
  [09-planes.md](09-planes.md) §1).
- **Plane drop is a prefix range-delete** on each plane-prefixed table plus
  removal of the plane's vector-index sidecars — no per-record garbage
  collection.
- **Parallel edges are allowed**: `edge_id` is part of the adjacency key, so
  multiple same-type edges between the same pair coexist. Extraction
  pipelines produce these routinely.
- **Deletes**: deleting a node removes its adjacency entries (both
  directions), its `label_idx`/`ext_keys`/`prop_idx`/`node_plane` entries, and
  all incident edges — cascading through their own adjacency entries — in one
  write transaction. No tombstones at this layer — the KV handles space
  reclamation. Deleting an already-absent node or edge is `Ok(())`, not an
  error: idempotent, matching `delete_prefix`'s posture.
- **Property mutation** (`set_prop`/`remove_prop`): since a record's
  properties live in one blob, mutating a single key is read → decode →
  modify the map → re-encode → write back. No separate per-property storage
  cost or migration; adding or removing a key is exactly as cheap as
  possible given "one blob per record". Mutating a non-existent record is a
  `NotFound` error; removing an absent *key* from an existing record is not
  (soft schema — properties shrink freely).

## 4. Properties: soft schema, self-describing

A property set is an open map — no fixed columns, no DDL; any node/edge may
gain or lose properties at any time. Each property carries not just a value
but an optional natural-language description, making records
**self-describing** — an LLM (via MCP) can read *and write* what a property
means, not only what it holds:

```
Properties = Map<String, PropDesc>

PropDesc {
    description: Option<String>,   // human/LLM-readable meaning of this property
    value:       PropValue,
}

PropValue = Null | Bool | Int(i64) | Float(f64) | Str(String)
          | Bytes(Vec<u8>) | Vector(Vec<f32>) | List(Vec<PropValue>)
          | Map(BTreeMap<String, PropDesc>)
```

Notes:

- `description` is `None` for the common case and costs one byte in the
  encoding when absent; property maps without descriptions pay essentially
  nothing.
- Nested `Map` values reuse `PropDesc`, so descriptions are available at every
  nesting level.
- Descriptions are **data, not schema**: two nodes may describe the same
  property key differently. The soft-schema catalog (computation layer)
  aggregates per-`(label, property)` descriptions and surfaces the dominant
  ones through introspection — that aggregate is what the MCP layer serves to
  LLMs as "schema", descriptive rather than prescriptive.
- Codec: MessagePack vs `postcard` vs custom — decided by a small benchmark on
  decode-heavy traversal workloads (M1). Codec version recorded in `meta`.
  Reads must be able to skip descriptions cheaply (traversal filters touch
  values, not descriptions), which the benchmark should measure.
- **Enforcement lives elsewhere**: storage never rejects a shape. Advisory
  constraints (warn/reject modes) can come later in the catalog without any
  storage change.
- Large values (long text, big vectors): stored inline in v1. If blobs start
  dominating page churn, add an overflow table keyed by `(record_id, prop_id)`
  — tracked as an open question.

## 5. Vector storage and index

- `Vector` properties are stored in the record blob (**the KV is the single
  source of truth**) and additionally registered in a vector index when one is
  declared for a `(plane, label, property)` triple — each plane's index is its
  own sidecar, so plane drop is a file delete and small planes can skip
  indexing entirely (brute force below a threshold).
- `VectorIndex` trait mirroring `StorageEngine`'s role:

  ```rust
  trait VectorIndex {
      fn insert(&mut self, id: u64, vec: &[f32]) -> Result<()>;
      fn remove(&mut self, id: u64) -> Result<()>;
      fn search(&self, query: &[f32], k: usize, filter: Option<&IdFilter>)
          -> Result<Vec<(u64, f32)>>;
      fn persist(&self, path: &Path) -> Result<()>;
  }
  ```

- v1 implementation: HNSW (`usearch` / `hnsw_rs` / hand-rolled — benchmark at
  M3 before committing), persisted as a **sidecar file** next to the DB file.
- Consistency: index updates ride on the write-transaction commit; the sidecar
  carries the committed transaction ID it reflects. On open, version mismatch
  or corruption ⇒ rebuild from the KV. WAL-integrated durability is a v2
  concern.
- `search` takes an optional ID filter so the executor can push label/property
  predicates into the ANN search (filtered HNSW) instead of over-fetching.
- Deletes are tombstones: a removed node stays in the graph for connectivity
  but is never returned. Removing the entry node hands the role to the
  tallest live node and lowers `top_layer` to its height, so `entry` and
  `top_layer` always agree with a live node (the invariant `is_wellformed`
  checks on load); removing the last node empties the index and the next
  insert becomes the entry. Tombstones are reclaimed only by a rebuild from
  the KV.
- Search is `&self` and uses a per-thread scratch (generation-stamped visited
  set plus heaps) rather than allocating per query; the build path uses the
  index-owned scratch. The scratch costs 4 bytes per node on every thread
  that searches, for the thread's lifetime, so it is kept between searches
  only while under `RETAINED_SCRATCH_BYTES` (16 MiB, 4M nodes); a thread
  that served a larger index drops it after the search and that query
  allocates as before the scratch existed.

## 6. Transactions

Inherited from redb in v1:

- Serializable MVCC — many concurrent readers, one writer.
- Readers get a stable snapshot; long traversals never block writes and are
  never torn by them.
- Write batching at the graph layer (e.g. bulk ingest API) amortizes commit
  cost; the single-writer ceiling is an accepted v1 constraint (revisit if
  ingest throughput demands a RocksDB backend or group-commit machinery).

### 6.1 Native engine commit contract

The native LSM (`storage/native`) commits a transaction as one
length+CRC-prefixed WAL batch, `fsync`s it, notifies the replication observer,
then publishes it to the memtable under the store write lock. The rules that
follow from that ordering:

- **`commit` returns `Ok` exactly when the batch is durable and visible.** The
  flush and compaction a commit may trigger run *after* publication, so their
  failure is not the commit's failure: it is logged (`tracing::error!`) and
  kept in `NativeEngine::last_maintenance_error`, and the next commit retries
  naturally (a failed flush leaves the memtable over threshold, a failed
  compaction leaves the runs in place). That accessor is the only surface
  today — `Database::check`/stats do not yet read it, so a persistently
  failing compaction (e.g. one rotted block in any run, which fails every
  merge with `Corrupt`) shows up only in the log while the run count grows;
  wiring it into `check` is API-layer work still to do. Callers — the API
  layer applies index/keyword events only after `Ok` — may rely on `Err`
  meaning "nothing landed".
- **A failed flush never moves the WAL cursor off the truncated file.** The
  truncation is `set_len(0)`, seek to 0, then fsync, in that order: since the
  engine keeps committing after a failed fsync, a cursor left at the old end
  would put every later batch behind a zero-filled hole that replay reads as
  an empty torn tail. A cfg(test) fault seam (`sst_write_fault`,
  `wal_sync_fault`) fails these steps deterministically in tests.
- **Directory metadata is fsynced.** An SST's temp+fsync+rename is followed
  by an fsync of the directory, and so is the WAL truncation that depends on
  it; otherwise the SST's name could be lost in a crash after the WAL that
  held its records was already cut. Compaction unlinks the runs it merged
  newest first and then fsyncs the directory, so a crash cannot bring back
  an old run's put without the newer run's tombstone that the merged run
  GC'd away. A brand-new store fsyncs the directory once after creating its
  `wal`, so the commits before the first flush are not durable in a file
  whose name is not. No-op on non-unix.
- **A WAL record body is at most `u32::MAX` bytes.** A larger serialized
  batch is refused with `Error::InvalidArgument` before a byte is written;
  the alternative (a wrapped length prefix) would be a record replay treats
  as a torn tail — a commit reported durable, then lost.
- **Replicated sequences only advance.** `apply_replicated` lands a batch at
  its master's own `seq`; a `seq` at or below the replica's `committed_seq`
  is refused with `Error::Conflict` (the follower treats any error as
  "resync from a fresh snapshot", which re-captures the batch). Landing it
  would stamp versions older than ones already visible.
- **The WAL observer runs outside its registration mutex** (a blocking
  subscriber cannot wedge `set_wal_observer`); ordering is still strict
  commit order because every commit path holds the write gate for the whole
  of `durable_commit`.
- **Torn tail, and damage before it.** Replay stops at the first short or
  checksum-failing record; every earlier commit is intact. A crash can tear
  only the last record, since each commit is fsynced before the next is
  written, so replay then scans past the bad record for an intact chain of
  later commits. Finding none, it is a torn tail and the WAL is truncated
  there silently. Finding some, it is damage — a crash cannot leave intact
  commits behind a bad record — and what the open does is
  `WalRecovery`'s choice: `Truncate` (the default, `Database::open`) keeps
  what precedes the damage, discards the stranded commits and logs a
  `tracing::warn!` naming the offset and their count; `RefuseIntact`
  (`Database::open_with`, the CLI's global `--refuse-intact`) fails the open
  with `Error::Corrupt` and truncates nothing, so the file can be copied
  aside first. A torn tail opens under either.
- **Flush I/O runs outside the store write lock.** A commit publishes under
  the write lock and releases it; the flush then writes and fsyncs the SST
  under the store *read* lock, so readers are served throughout. That is
  sound because the memtable changes only inside `durable_commit` and the
  write gate makes this the only one in flight: between publish and the
  swap the memtable is immutable and the SST is an exact copy with the same
  sequences. Only the swap (run in, memtable out) takes the write lock; a
  reader before or after it sees the same versions. A failed flush leaves
  the memtable and the SST number in place for the next commit's retry.
- **Compaction streams.** Once more than `COMPACTION_TRIGGER` runs exist the
  writer merges them all into one: each run is swept block by block
  (`Sst::entries`, bypassing the block cache so a sweep does not evict what
  readers are using), a `BinaryHeap` k-way merge yields one `(table, key,
  seq DESC)` stream — a later run wins a tie — and the version GC runs over
  that stream one key group at a time straight into the new file. Memory is
  O(runs × block) plus one key's versions, not the sum of the runs. The
  merged run is stamped with the newest `max_seq` of its inputs. Range
  reads still materialise the requested range per run (a `BTreeMap` per
  call); that is unchanged.

### 6.2 SST file format

An SST (`storage/native/sst.rs`) is data blocks, an index block, a Bloom
block and a fixed 56-byte footer whose magic names the format version:

- **v1 (`DRSS`)** — blocks carry no checksum. Read-only: readers still open
  v1 files (a v1 run is rewritten as v2 by the next compaction), and the
  writer never emits it. A compaction only fires above `COMPACTION_TRIGGER`
  runs, so a store that settles below it keeps v1 blocks indefinitely: `drsg
  check` counts them and `drsg upgrade` rewrites them, one run at a time,
  re-encoding the entries as they stand rather than merging, so no version is
  reclaimed and the store holds what it held. The pass takes the writer slot
  and is safe to interrupt — each run is swapped in and its predecessor
  unlinked before the next is read.
- **v2 (`DRS2`, current)** — every block (data, index, bloom) ends with a
  CRC-32 of its bytes; the index/footer lengths include the 4-byte trailer.

Rules readers honour for either version:

- **Corruption is `Error::Corrupt`, never "absent".** A block whose CRC does
  not match, whose bytes do not decode to whole entries (v1 has only this
  check), or that lies outside the file per the footer/index, fails the read
  (`get`/`range`/`entries`) or the open (index/bloom). Iteration must not
  stop quietly at a broken entry: that reported bit-rot as a missing key,
  and a compaction over such a run would have dropped the tail of the block
  for good. Only verified payloads enter the block cache.
- **Reads are positional.** Blocks are read with `pread` (`seek_read` on
  Windows) against a shared `File`, never through a seeking cursor under a
  mutex, so concurrent readers of one run do not serialize.

## 7. Testing strategy

- Property-based tests: random operation sequences applied both to the real
  engine and to a naive in-memory model graph; states must match.
- **Crash-recovery (M5, deterministic — `tests/durability.rs`,
  `tests/reopen.rs`):** a fault-injecting `StorageEngine` wrapper fails the
  Nth mutating op or the commit, proving graph ops propagate a backend error
  rather than half-applying, and that a failed commit is atomic (prior
  committed state exactly intact). Plus reopen tests: closing and reopening
  the database (native by default, redb in CI's redb job) restores every
  layer — records, external keys, adjacency, the HNSW index (rebuilt from
  the KV), the catalog, plane properties — matched by a proptest of random
  batches with a reopen between each.
- **Crash recovery on the native engine** (native-only):
  - *Power loss* — `tests/crash.rs`: the WAL cut at every byte of its last
    three records reopens, under `RefuseIntact`, to exactly the whole
    commits before the cut and accepts the next commit; a byte flipped
    anywhere in any record but the last is refused under `RefuseIntact`
    with the file untouched, and truncated to the commits before it by
    `Truncate`.
  - *A crash inside maintenance* — `engine_tests.rs`: the store's real files
    captured at each point of a flush (half-written `.tmp`, run renamed
    with the WAL uncut, WAL cut) and of a compaction (merged run beside all
    old runs, then each newest-first unlink) all reopen to every commit, a
    tombstone over an older run's put holding throughout.
  - *A process crash* — `tests/crash_kill.rs` (unix): the test binary runs
    itself again as a writer that prints each acknowledged commit, and is
    killed with SIGKILL at a random point. Each reopen must hold every
    acknowledged commit and at most the one in flight, each whole (a node
    and its edge, or neither), with the vector and keyword indexes rebuilt
    without the sidecars a killed process never writes. A second test
    carries 128 KiB a node so the kills land across flushes and a
    compaction. The seed is printed and `DRSG_CRASH_SEED` repeats it;
    `DRSG_CRASH_ROUNDS` lengthens the run. Its own binary because a forked
    child holds the parent's lock files until it execs.
- **Benchmarks (M5 — `benches/graph.rs`, criterion):** insert / point-lookup /
  1-&-2-hop expand (in-memory vs whichever on-disk backend is compiled in) and
  vector search (brute force vs HNSW) —
  the numbers that gated the moka cache and the HNSW sidecar, both since
  shipped. External-DB
  comparison (Kùzu/Neo4j) is a separate later effort.
- The in-memory `StorageEngine` keeps the upper-layer suite fast. Its
  committed snapshot is `Arc`-shared (M5), so a read is an O(1) pointer clone
  and a write is copy-on-write — no longer a full deep copy per read.
- **Native engine invariants are tested where they live** (`native/mod.rs`,
  `native/sst.rs`, `conformance_tests.rs`): a torn WAL tail, an oversized
  WAL record, a commit whose flush fails and a commit after a WAL
  truncation whose fsync failed (both via the injected-fault seam), a
  reader served while a flush is parked mid-I/O, the HNSW scratch cap, the
  streaming merge
  against the map union, a sweep over a rotted block ending in `Corrupt`,
  v1 files still opening, retention reclaiming versions on compaction, and
  a reader pinned through compaction. The HNSW entry-point rule is checked
  by `is_wellformed` after removals (`hnsw.rs`), and the external-key
  ownership rule by the graph-layer and `tests/bulk.rs` tests.

## 9. Replication (`serve --follow`)

**Status: shipped.** A read-only replica of another running `drsg serve`,
for scaling reads across a cluster of agents without funnelling every query
through one process — the escape hatch arch/08 §4 named when it accepted
"one process owns the database" as a v1 limit.

**Scope, decided up front:** read-scaling only, no promotion/failover — the
master stays the permanent single writer. Every (re)connect does a full
resync from scratch; no partial/bounded-WAL catch-up. Whole-database, not
per-plane — the WAL has no cheaper per-plane filter without inspecting every
key.

**Reused rather than reinvented:**

- **The WAL itself.** Each commit's `WalBatch { seq, ops }` (§6's on-disk
  form) is exactly the wire format replication needs — raw
  `(table, key, value | tombstone)` triples, shipped as-is to `/ws/wal`
  subscribers. This is what makes replication byte-for-byte faithful,
  including tables the graph API doesn't itself model (indices, counters) —
  a graph-semantic replay (`create_node`/`create_edge` calls) would miss
  those.
- **`Database::snapshot`/`restore`** (§8, ROADMAP §6). The one-shot bootstrap
  bundle a fresh or reconnecting replica pulls from the master's
  `GET /snapshot`, unchanged: id-faithful, lands the source's exact commit
  sequence, and `restore` already refuses a non-empty target.
- **The `/ws` + broadcast ordering already used for `ChangeSet`** (arch/08
  §5.3): a follower subscribes to `/ws/wal` *before* pulling its snapshot,
  so nothing committed on the master during the pull is ever missed — any
  batch that lands before the snapshot's own cutover sequence is already
  reflected in it and is simply skipped.
- **The per-method `Access` gate** (arch/08). Refusing writes needed no
  per-method change — a `ReadOnlyAuthorizer` decorator that never grants
  `Write`/`Admin` regardless of the token, layered alongside the Origin
  guard and the bearer token as a third, independent gate.

**Storage-layer specifics:**

- `NativeEngine` gained a `read_only: bool`, fixed at open
  (`NativeEngine::open_read_only`) for the engine's whole lifetime — a
  replica never gets promoted, so this needs no runtime setter.
  `begin_write` refuses immediately when set; `apply_replicated` (the
  replica's own write path, landing a batch at its master's exact `seq`)
  bypasses it entirely, since it isn't the gate this flag exists for. It
  does enforce §6.1's ordering rule: a batch at or below the replica's
  `committed_seq` is `Error::Conflict`, and the follower resyncs. So that
  this never fires on a healthy follow, `restore` lands its one commit at
  the snapshot's own sequence (`max(next free, snapshot seq)`, via
  `NativeWriteTxn::commit_at_least`) rather than allocating the replica's
  next one: a fresh replica's bootstrap takes engine sequence 1, the restore
  lifts it to the master's sequence, and the master's next live batch —
  one past that — is accepted. The one sequence a restore cannot adopt is
  one at or below the replica's own (a master that never wrote past its
  bootstrap, sequence 1): moving sequences backwards is exactly what the
  rule forbids, so the restore lands at 2, the master's first batch (2) is
  refused, and the follower resyncs once — the snapshot it pulls then
  includes that batch and stands at 2, which it adopts. Pinned by
  `a_fresh_replica_adopts_the_snapshot_sequence_and_accepts_the_next_batch`
  and `a_never_written_master_costs_a_fresh_replica_one_resync_not_a_loop`
  in `api/snapshot.rs`.
- `Database::init`'s one-time-per-open plane/counters bootstrap, and
  `restore`, both need to succeed on a read-only-opened engine — they're the
  engine's own setup, not a caller's write. Both go through a
  `begin_write_unchecked` path at the storage layer instead of the
  read-only-gated `begin_write`.
- A commit-time observer (`Database::on_wal_commit`, mirroring the existing
  `ChangeObserver` — synchronous, cheap, the web layer forwards into a
  broadcast channel) fires right after the WAL fsync, so a subscriber only
  ever sees a batch that is already durable on the master.
- Native-only: replication mirrors the native engine's own WAL, so
  `redb-backend`/in-memory databases return `Error::Unsupported` from
  `apply_replicated`/`on_wal_commit` rather than participating.

**Out of scope, deliberately:** scoped read-only API tokens (today's single
shared token already covers "read only" via `ReadOnlyAuthorizer`; a future
scoped-key backend, mentioned in arch/08's auth section, slots in without
touching this design).

## 10. Open questions

1. ~~**Property codec** — MessagePack vs postcard vs custom.~~ **Resolved
   (M0/M1): postcard.** bincode was the other leading candidate but is
   unmaintained (RUSTSEC-2025-0141); postcard has a versioned wire-format
   spec independent of the crate, which durable on-disk data needs. Revisit
   only if decode-heavy traversal benchmarks (M2) show it's a bottleneck.
2. ~~**HNSW library vs hand-rolled.**~~ **Resolved (M3): hand-rolled,
   pure-Rust.** `usearch` is C++ (contradicts the no-C++-build-chain ethos
   that chose redb over RocksDB); hand-rolling keeps the on-disk format ours
   (the bincode lesson). An exact `BruteForceIndex` is the small-plane impl
   *and* the recall oracle the HNSW is tested against (recall@10 ≥ 0.85).
   The registry declares indexes durably in `meta` and can always rebuild the
   HNSW from the KV, so the KV stays the single source of truth. The graph
   *sidecar* was deferred at M3 but has since shipped as a pure open-time
   cache: one `<db>.hnsw` file stamped with the commit sequence it was written
   at, accepted on open only when that stamp matches the data and rebuilt from
   the KV otherwise — so a stale or hand-edited sidecar degrades to a slower
   open, never to a wrong index.
3. **Overflow storage for large blobs** — needed in v1 or defer?
4. **Adjacency value payload** — should `adj_fwd` duplicate a few hot edge
   properties (e.g. weight) to avoid an `edges` lookup during weighted
   traversal? Measure first.
5. ~~**Single-writer ceiling** — acceptable through v1?~~ **Resolved (M5):
   accepted.** The benchmarks put point lookups and 1-hop expansion in the
   microsecond range with MVCC keeping readers genuinely concurrent, so the
   ceiling binds only write-heavy workloads, which is not the profile this
   engine targets. `write_gate` serializes writers within the process, and the
   `LOCK` file refuses a second one across processes — several writers share
   one `drsg serve` instead (08 §4.2).
6. **Description indexing** — should property descriptions themselves be
   embeddable/searchable (e.g. semantic search over what properties mean)?
   Natural M3+ extension; no storage change needed if they stay in the blob.
7. **`node_plane` reverse table vs encoding plane into the node ID** — packing
   `plane_id` into the high bits of `node_id` would kill the extra lookup but
   caps planes/IDs and complicates copy/move (ID changes on move). Current
   choice: separate table; revisit if the resolve hop shows up in profiles.
8. ~~**Vector-index sidecar proliferation** — thousands of tiny planes ⇒
   thousands of files?~~ **Resolved: not a problem by construction.** The
   sidecar is one file per *database*, not per plane or per index, so plane
   count doesn't multiply files. No container format was needed.
