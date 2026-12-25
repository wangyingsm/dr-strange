# Proofs

Lean 4 models of core logic, the properties proved of them, and a differential
test that ties each model to the Rust it describes.

The method: write a small model of one piece of the engine in Lean, prove what
the engine relies on it for, and compile the same definitions into an oracle.
A Rust test then sends thousands of random and malformed inputs to both the
oracle and the real code, and demands the same answer from each. The proof
makes a statement about the model; the test makes the model a description of
the code.

```console
$ just gate-verify
```

It runs `lake build` (every proof, and the axiom pins in `Drsg/Audit.lean`),
`lake env leanchecker Drsg` (the compiled proofs replayed through a second
kernel), and the differential tests against the built oracle: `lean_keys`, and
a test beside each other model's code, which reaches the oracle through the
dev-only `dr-strange-lean` crate. Lean comes from
[elan](https://github.com/leanprover/elan), which reads the version from
`lean-toolchain`. No Mathlib: the proofs use Lean's core
library only.

## What is proved

`Drsg/Bytes.lean` and `Drsg/Prefix.lean`, `Drsg/Keys.lean`: the key layouts of
`crates/dr-strange-core/src/storage/keys.rs` and the scan bound in
`storage/engine.rs`.

| Theorem | What the engine relies on |
|---|---|
| `scan_range_iff_prefix` | The range `[p, prefix_successor(p))` holds exactly the keys that start with `p`. Every prefix scan and `delete_prefix` reads that range. |
| `be_lt_iff`, `unbe_be`, `be_unbe` | Big-endian integers: byte order is numeric order, and encoding and decoding undo each other. |
| `nodeKey_lt_iff`, `labelIdxKey_lt_iff`, `adjKey_lt_iff`, `historyKey_lt_iff` | Byte order of a key is the lexicographic order of its fields. |
| `plane_major` | Plane is the leading dimension: every key of a lower plane sorts first, whatever follows. |
| `parseNodeKey_nodeKey`, `parseAdjKey_adjKey`, `labelIdxNode_labelIdxKey`, `parseHistoryKey_historyKey` | Every parser reads back what its encoder wrote. |
| `nodeKey_of_parse`, `adjKey_of_parse` | A parser accepts only what the encoder writes, so two keys never read as one. |
| `adj_scan_exact`, `adj_prefix_sound`, `adj_typed_prefix_sound` | A node's adjacency scan, typed or not, returns exactly that node's entries. |
| `meta_families_disjoint` | No key of one meta-table family (the fixed names, `counters/`, `expiry/`, `hist:`, `vidx:`, `kidx:`, `dl:`, `dlr:`, `dt:`, `dtr:`) equals a key of another. |
| `parseDecl_declKey` | An index declaration whose label holds no NUL reads back as written. |
| `parseDecl_nul_label_misreads` | One whose label holds a NUL does not, which is why a declaration refuses such a label. |

`Drsg/Frames.lean`: the snapshot stream of
`crates/dr-strange-core/src/api/snapshot.rs`, tested by its `lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `readAll_stream` | A whole bundle reads back as the frames written. |
| `readAll_cut` | A bundle cut at any byte short of its end reads, if at all, as a proper prefix of its frames. |
| `restore_refuses_a_cut` | So a format-3 bundle cut anywhere — between frames, inside a length, inside a body — is refused. |
| `restore_accepts_the_whole` | A whole format-3 bundle restores. |
| `restore_accepts_a_legacy_bundle` | A whole format-1 or format-2 bundle, which has no `End`, still restores. |
| `a_legacy_cut_restores` | Why format 3 exists: without `End`, a bundle cut after its manifest restores as an empty database. |

`Drsg/Lsm.lean`: reads across the runs of
`crates/dr-strange-core/src/storage/native/mod.rs`, the order `open` puts them
in, and compaction's unlinks, tested by `storage::native::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `get_reverse` | Runs read newest first, the first with a visible version answering, return the newest visible version among them all — when the runs are oldest first. |
| `open_order_ascends` | Sorting by stamp puts runs oldest first, whatever order their files list them in (B2). |
| `file_order_misreads` | Why: ordered by file number, a rewritten old run answered first. |
| `look_gc` | At or above the floor, a compacted run reads as its inputs did, except that a key whose versions all lie at or below the floor and end in a tombstone may be gone. |
| `crash_after_unlinks` | A crash after any number of compaction's oldest-first unlinks reads, at or above the floor, as before the compaction (B1). |
| `newest_first_unlinks_resurrect` | Why: removed newest first, a crash brought a deleted key back. |

`Drsg/Floor.lean`: the floor below which the same engine refuses a snapshot,
tested by the same `lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `admitted_reads_true` | Every snapshot `begin_read_at` admits reads true, under any retention, widened or not (B15). |
| `raise_sound`, `compact_sound` | Raising the floor, then compacting at it, keeps that — a crash between the two included. |
| `lost_floor_misreads` | Why the floor is a file: kept in memory, a reopen with wider retention readmitted a compacted snapshot. |
| `commit_sound` | A commit keeps it. |
| `restore_sound` | A restore keeps it for the source's history, because history starts at the restored commit. |
| `unfloored_restore_misreads` | Why: without the floor, a snapshot before the restored commit read as an empty store. |
| `replica_sound` | A replica applying its master's batches reads as its master does, its floor rising where the master's sequence jumps. |
| `unfloored_replica_misreads` | Why: without that, a replica read the store its master's restore had replaced. |

`Drsg/Wal.lean`: the write-ahead log of the same engine, a failed append and
its rollback, tested by the same `lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `commit_inv` | Any commit, under any armed seams, leaves the log holding the acknowledged commits whole — once broken, plus at most the one record whose cut failed. |
| `replay_after` | So from any open, through any commits and reopens, replay reads every acknowledged commit and no other, short of a failed cut, and then that one besides (B3). |
| `reopen_keeps` | A reopen keeps every acknowledged commit, in order. |
| `torn_strands_later_commits` | Why the cut: a torn record left in place ended replay before the commits after it. |
| `unsynced_replays_a_failed_commit` | And a record whose fsync failed replayed a commit reported as failed. |

`Drsg/Follow.lean`: what a `serve --follow` replica applies of its master's
commits — the master's feed, the replica's `read_wal` and `forward_tail` in
`crates/dr-strange-web/src/follow.rs` — tested by its
`forwarding_agrees_with_the_lean_model`.

| Theorem | What the engine relies on |
|---|---|
| `read_prefix` | Whatever the socket does — cut short, closed, failed, pings between, a message that does not decode — the reader forwards a prefix of what was sent. |
| `applied_gapless` | So a replica applies a prefix of its master's commits past the snapshot, never one over a gap (B21). |
| `skipping_feed_leaves_a_gap` | Why the master ends the feed: skipping a commit it could not encode, its replica applied the next one over the gap. |
| `skipping_reader_leaves_a_gap` | Why the reader ends the stream: skipping a message it could not decode did the same. |

`Drsg/Sync.lean`: the edge plan of an incremental sync, `diff_edges` in
`crates/dr-strange-llm/src/preprocess/sync.rs`, and what applying it leaves,
tested by `preprocess::sync::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `diff_final` | The plan, fact by fact: what it creates was not yet asserted, what it deletes was standing, and each key not yet asserted ends holding what the facts assert. |
| `sync_holds_the_facts` | So after the node cascade, the deletes and the creates, the plane holds exactly the edges the tree asserts, those on a re-created node included (B13). |
| `relabel_lost_its_edges` | Why: judged unchanged, an edge on a re-created node was left to the cascade and never written back. |

`Drsg/Truth.lean`: how a Cypher predicate becomes a core filter,
`crates/dr-strange-parser/src/compile/truth.rs`, against openCypher's
three-valued logic, tested by `dr-strange-parser`'s `lean_truth`.

| Theorem | What the engine relies on |
|---|---|
| `is_exact` | Each predicate's two compiled forms hold in core exactly where openCypher calls it true and where it calls it false, however predicates nest: under `NOT`, `AND`, `OR`, `IS NULL`, and as operands of a comparison or `IN`. |
| `filter_exact` | So a `WHERE` keeps a row exactly where openCypher calls the predicate true, and a missing value never satisfies a negation. |
| `two_valued_keeps_unknown` | Why: compiled straight to core, `(n.a > 1) = false` kept a node with no `a`, which openCypher calls unknown. |

`Drsg/Robots.lean`: which paths a `robots.txt` group permits, `matches` and
`Robots::allows` in `crates/dr-strange-web/src/fetch/robots.rs`, tested by
`fetch::robots::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `matches_iff` | The greedy walk, leftmost occurrence of each part and the `$` tail checked at the path's end, holds exactly where the pattern's `*`-separated parts occur in the path in order, the first at its start, and with a `$` nothing after the last. |
| `allows_iff` | A path is permitted exactly where every rule matching it is matched by an `Allow` at least as long: the longest pattern decides, a tie going to `Allow`. |
| `leftmost_tail_refused` | Why the tail is checked at the end: found leftmost, the last part of `/*b$` left `ab` of `/bab` and the walk refused a path the pattern matches. |

`Drsg/Hunks.lean`: the changed lines of a unified diff, `hunks` in
`crates/dr-strange-mcp/src/affected.rs`, which `affected` reads to find the
symbols a change touches, tested by `affected::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `hunks_render` | On a well-formed diff, each hunk's new-side lines come back under its own file, in order — a deletion's at the line it was taken from — whatever its content lines read like, `+++ x` and `@@ …` included. |
| `content_read_as_header` | Why the lines a header announces are read as content: read for its prefix, an added line `++ b/z` named a file `z`, and the next hunk was filed under it. |

`Drsg/Calendar.lean`: calendar days as epoch days, `days_from_civil`,
`civil_from_days` and `civil_date` in `crates/dr-strange-core/src/time.rs`,
which `AS OF`, `history` and every timestamp the engine writes go through,
tested by `time::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `from_to` | Every date `civil_date` accepts counts to a day number that reads back to it, for any year, negative ones included. |
| `to_from` | Every day number reads as a date `civil_date` accepts, which counts back to it: the two are inverse bijections between valid dates and all integers. |
| `written_reads_back` | So an instant `epoch_ms_to_rfc3339` writes is a valid date and time that `rfc3339_to_epoch_ms` reads back as the same second. |
| `feb_30_was_march_2` | Why a date is validated: `2023-02-30` does not exist, and read without validation it was `2023-03-02`. |

`Drsg/Guard.lean`: the fetch guard's address policy, `classify` and
`embedded_v4` in `crates/dr-strange-web/src/fetch/guard.rs`, which decides
which addresses the server may connect to when a client names a URL, tested by
`fetch::guard::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `v4_iff` | A v4 address is refused exactly where it lies in one of IANA's special-purpose blocks: `0/8`, loopback, the private ranges, link-local, broadcast, multicast, documentation, CGNAT, benchmarking, IETF assignments and reserved space. |
| `v6_iff` | A v6 address is refused exactly where it lies in a special-purpose v6 block (`::`, `::1`, multicast, unique-local, link-local, site-local, local-use NAT64, documentation), or carries a refused v4 address in one of six forms: v4-mapped, v4-translated, NAT64, v4-compatible, 6to4 and Teredo. |
| `every_spelling_refused` | So no spelling of a refused v4 address is fetched. |
| `translated_and_site_local_passed` | Why the last two were added: `::ffff:0:127.0.0.1` and `fec0::1` lie in refused space, and the guard let both through. |

`Drsg/Sum.lean`: integer arithmetic and `sum`, `arith` in
`crates/dr-strange-core/src/compute/expr.rs` and the `Sum` accumulator in
`compute/exec.rs`, tested by `compute::expr::lean_tests` and
`compute::exec::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `arith_exact` | An integer `+`, `-`, `*` or `/` answers the mathematical result, division truncating, or `Null` where that is outside `i64` or the divisor is zero: never a wrapped number. |
| `sum_exact` | An integer `sum` answers the mathematical total of its integers, nulls and non-numbers skipped, or `Null` where the total is outside `i64`. |
| `sum_perm` | So the order of the rows does not decide it. |
| `acc_fits_i128` | The 128-bit accumulator never overflows on fewer than 2⁶⁴ rows, so its additions are the mathematical ones. |
| `saturating_depends_on_order` | Why: the `i64` total saturating at each row summed `MAX, 1, -1` to `MAX - 1` and `MAX, -1, 1` to `MAX`. |

`Drsg/Compare.lean`: an integer against a float, `cmp_int_float` and
`cmp_int_float_partial` in `crates/dr-strange-core/src/compute/expr.rs`, which
`ORDER BY`, `DISTINCT` and `WHERE` use for an `Int` against a `Float`, tested by
`compute::expr::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `cmp_exact` | Rounding the integer, comparing as floats and settling a tie in integers answers the exact order of the integer and the float's value, `-0.0` being `0` and a NaN past `+∞`, for every `i64` and `f64`. |
| `partial_exact` | So a filter compares exactly too, a NaN incomparable. |
| `rounded_alone_ties` | Why the tie is settled: `2⁵³ + 1` rounds to `2⁵³`, and a filter comparing the rounded integer alone called the two equal. |

`Drsg/Order.lean`: the order over property values and their equality,
`total_cmp`, `partial_cmp` and `values_eq` in the same file, tested by the same `lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `cmp_pre` | `total_cmp` is a total preorder over every value, lists and maps at any depth: what `sort_by` and an ordered set need of it. |
| `int_float` | Its place for an integer against a float is the one `cmp_int_float` answers. |
| `filter_agrees` | Wherever a filter can compare two values, the order answers the same, so `WHERE` and `ORDER BY` never disagree. |
| `same_iff` | `=` holds exactly where the order ties and neither value holds a NaN, lists and maps at any depth, so `DISTINCT` and grouping never part what `=` calls equal. |
| `content_parts_lists` | Why `=` reads a list item by item: by type and content `[1]` was not `[1.0]`, which `DISTINCT` held as one. |
| `nan_last` | Every NaN is one value, after every other number. |
| `total_order_parts_the_zeros` | Why floats are not in IEEE `totalOrder`: it parted `-0.0` from `0.0`, which `=` calls equal, and put a negative NaN before every number. |

`Drsg/Tail.lean`: what a `RETURN` answers, `row_tuples`, `grouped_tuples` and
`execute_table` in `crates/dr-strange-core/src/compute/exec.rs`, tested by
`compute::exec::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `distinct_snoc` | `DISTINCT` keeps a tuple exactly where no earlier one equals it. |
| `group_eq`, `group_keeps` | Each distinct key has one group, in the order the keys first appear, holding every row with that key in row order; every row is in one. |
| `fold_count`, `fold_collect`, `fold_best` | `count` and `collect` are of the values that are not null; `min` and `max` are the least and the greatest of them, the first where several tie. |
| `fold_distinct` | A `DISTINCT` aggregate is the plain one over the distinct values. |
| `grouped_distinct` | No two groups' tuples are equal, so `RETURN DISTINCT` beside an aggregate has nothing to drop, which is why `grouped_tuples` ignores it. |
| `sort_ordered`, `sort_perm`, `sort_stable` | `ORDER BY` puts the tuples in the order asked for, the same tuples, and leaves those its keys tie as they were. |
| `pages_join`, `page_rest` | Over one ordering, a page by `SKIP` and `LIMIT` and the next hold every tuple of both once. |

`Drsg/Nearest.lean`: the nearest `k`, `top_k` in
`crates/dr-strange-core/src/storage/vector.rs`, and `ranked_live` in
`crates/dr-strange-core/src/api/cache/mod.rs`, which every vector search ends
in, tested by `api::cache::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `kept_is_the_first` | A heap that pops its last item whenever it holds more than `k` is left with the first `k` of all the items, by distance and then id, however the heap is laid out. |
| `any_order_answers_alike` | So the order the items came in does not change the answer, |
| `fewer_are_the_first_of_more` | and asking for fewer answers the first of what asking for more does. |
| `live_is_the_first_let_through` | Asking for four times as many until `k` hits may be answered gives the first `k` a filter lets through, as if it had run before the cut. |
| `dropped_last_costs_nothing` | A hit no metric can score ranks last, so dropping it costs no slot, and one search is enough. |
| `distance_alone_keeps_either` | Why ties are broken by id: by distance alone, which of two tied items was kept was up to the heap. |

`Drsg/Cycles.lean`: an order over a graph and the cycles that deny one,
`toposort`, `cycle_witness` and `cycles` in
`crates/dr-strange-core/src/compute/algo.rs`, tested by
`compute::algo::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `every_node_is_placed` | An order holds every node once: it is never cut short. |
| `an_edge_climbs`, `a_generation_is_a_depth` | A node's generation is above that of every node pointing at it, and one more than some such node's unless it is 0: its longest-path depth, so the nodes of one generation can run side by side. |
| `no_edge_points_back` | No node of the order points at itself or at one before it. |
| `the_named_node_is_on_a_cycle` | A node named in place of an order is on a cycle, not merely past one. |
| `ordered_iff_acyclic` | There is an order exactly when there is no cycle. |
| `each_reported_is_a_cycle` | Each cycle reported follows the graph's edges from a node back to it, and repeats no node on the way. |
| `none_iff_acyclic`, `none_iff_ordered` | Asked for one or more, `cycles` reports none exactly when there is none, so it and `toposort` never disagree. |
| `fewer_are_the_first_of_more` | A lower limit answers the first of what a higher one does. |
| `asked_for_none_it_proves_nothing` | Why a limit of 0 is refused: it answered every graph as one without cycles. |

`Drsg/Shortest.lean`: the shortest path, `shortest_path` in
`crates/dr-strange-core/src/compute/algo.rs`, tested by
`compute::algo::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `the_answer_is_a_path` | A path answered runs along the graph's edges from one end to the other, repeats no node, and costs exactly what is answered. |
| `no_walk_costs_less` | No other way there costs less. |
| `none_iff_barred` | No path is answered exactly when every way there costs infinity, or there is none. |
| `whole_laws` | The laws the three ask of costs can be kept: whole numbers keep them. |

`Drsg/Components.lean`: connected components, `connected_components` and its
`UnionFind` in `crates/dr-strange-core/src/compute/algo.rs`, tested by
`compute::algo::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `one_component_iff_joined` | Two nodes are given one component exactly when edges join them, whichever way each points. |
| `named_by_the_smallest` | A component is named by its smallest node, so its name does not depend on the order edges are read in. |
| `every_node_once` | Every node is answered once, in ascending order. |
| `the_count_is_of_components` | The count is the number of components. |

`Drsg/Diverge.lean`: where runs part, `branches_at`, `first_fork` and
`Walk::split` in `crates/dr-strange-replay/src/diverge.rs`, tested by
`diverge::lean_tests`.

| Theorem | What `diverge`, `compare` and `diff` rely on |
|---|---|
| `no_fork_iff_alike` | There is no first fork exactly when every run took the same steps. |
| `they_agree_until_the_fork` | Every run shares the steps before the first fork, and some two differ at it. |
| `branches_split_the_runs` | A fork's branches hold every run once, most runs first, two runs in one exactly when they take the same step. |
| `every_line_is_true` | Runs listed as together are the same to their end; runs listed as forking share every step before it and not the one at it. |
| `runs_part_where_they_first_differ` | Two runs that differ are listed in two branches of one fork, at the first step they differ at. |
| `no_run_is_lost` | Followed down, the listing ends every run in one place, once. |

`Drsg/Counters.lean`: a plane's summary counters, the `CounterDelta` a write
transaction folds into the stored row in `crates/dr-strange-core/src/api/mod.rs`,
against the scan in `compute/catalog.rs`, tested by `api::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `counters_are_scan` | After any transactions, committed or dropped, the stored row is what a scan of the plane would write: nodes, edges, each label and each edge type, through relabels, retypes and deletes that cascade to a node's edges, self-loops included. |
| `scan_counts` | That scan counts the nodes that carry each label, once each even where a stored node repeats it, and the edges of each type. |
| `never_clamped` | The clamp at zero never acts, so it hides no miscount. |
| `named_twice_counted_twice` | Why labels are a set: counted as given, one node labelled `["A", "A"]` was two under `A`. |

`Drsg/Sse.lean`: a streamed answer read as server-sent events, `lines` and
`events` in `crates/dr-strange-replay/src/sse.rs`, before it is recorded,
tested by `sse::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `lines_written` | The lines read are exactly the lines written, each ended by CRLF, LF or a bare CR, mixed as the server likes. |
| `every_stream` | Every text is some lines written so: no stream falls outside the theorem. |
| `endings_do_not_matter` | So the endings chosen never change the events. |
| `events_written` | The events read are exactly the blocks written, in order: each block's `data:` lines joined, under its last `event:`, comments and other fields passed over, a block without data dropped, and a last block kept though nothing closed it. |
| `bare_cr_ran_together` | Why a bare CR ends a line: read as `str::lines` does, two events became one, its data running on over the other's `data:`. |

`Drsg/Tools.lean`: which tool a name means, `names_tool` in
`crates/dr-strange-replay/src/tools.rs`, by which a replay finds the recorded
result of a call an MCP server is asked, tested by `tools::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `names_iff` | A name is a call's exactly when it is the tool's own name, or ends in the tool with the server before it as a whole segment: a separator, or the name's start, before the server, and a separator after it and before the tool. |
| `agents_forms` | So the forms agents write are matched, for any server and tool: `read`, `mcp__fs__read`, `fs_read`, `fs.read`. |
| `anywhere_took_a_part` | Why a whole segment: a server looked for anywhere made `offsite_read` the `read` of `fs`. |
| `overlap_was_missed` | Why every position is tried: over occurrences that do not overlap, `a_a` is missed in `xa_a_a_read`. |
| `two_servers` | What a name does not settle: with servers `my-fs` and `fs`, `mcp__my-fs__read` is either's. |

`Drsg/Binding.lean`: which recorded run a call belongs to when several agents
replay a group at once, `bind`, `binding` and `unbind` of `Relay` in
`crates/dr-strange-web/src/replay.rs`, tested by `replay::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `bound_iff` | After any answers served since the plane was last unbound, a tool-call id is bound to a run exactly when that run issued it and no other did. |
| `held_iff` | A call is held to a run exactly when it carries an id only that run issued, and none that only another did. |
| `avoid_iff` | The runs it is kept out of are the ones served, but the one it is held to. |
| `order_does_not_matter` | So the order answers were served in, the order ids are read in, and repeats of either never change the run. |
| `first_id_decided` | Why two runs hold nothing: by the first bound id read, one call was held to either run, as a hash set happened to order it. |

`Drsg/Canon.lean`: what a replay key covers, `NodeKey::of`, `NodeKey::child` and
`CallIds::position` in `crates/dr-strange-replay/src/canon.rs`, by which a
recorded answer is found, tested by `canon::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `message_exact` | The bytes a message's key hashes are those of no other message, and under no other parent: its role, its blocks, their order and boundaries, a result's error flag and media all count. |
| `parts_exact` | The same for a node that is not a message: its kind and its parts, however they are split. |
| `conversation_exact` | So two conversations have one key only when they began in the same environment and hold the same messages, or where SHA-256 cut to 96 bits gave two of the inputs they hashed one digest. |
| `positions_iff` | Tool-call ids are numbered alike in two conversations exactly when the same places share an id in both: the ids a run happened to use never matter, and which call a result answers always does. |
| `tags_alone_collide` | Why every field has its length: by tags alone, the texts `a` and `b` are written as the one text `aTb`. |

`Drsg/Json.lean`: JSON written with sorted keys, `sorted_json` in
`crates/dr-strange-replay/src/canon.rs`, the form in which a tool's input and
its definition enter a replay key, tested by `canon::lean_tests`.

| Theorem | What the engine relies on |
|---|---|
| `sorted_exact` | Two values are written alike exactly when they are the same but for the order of their objects' keys, at any depth: a client that orders an input otherwise finds its recording, and inputs that differ anywhere never share a key. |
| `unsorted_differ` | Why the keys are sorted: written in the order its map holds them, one object has two texts. |
| `unescaped_collide` | Why strings are escaped: without, the array of `a` and `b` is written as that of the one string `a","b`. |

`Drsg/Gate.lean`: who the server answers and how fast a token can be guessed,
`auth.rs`, `server.rs`, `assets.rs` and `replay.rs` in `crates/dr-strange-web/src`,
tested by `server::lean_tests`.

| Theorem | What the server relies on |
|---|---|
| `admits_iff` | A request is admitted exactly where its origin is allowed, it asks no more than a read of a replica, and it presents the token, or none is set and it is a loopback page on a loopback listener that no proxy forwarded. |
| `network_needs_the_token` | A request that shows it came from elsewhere, by the listener, a proxy's header or its origin, is admitted only with the token. |
| `tokenless_is_local` | A server that starts without a token listens on loopback and lists no origin off it. |
| `a_replica_only_reads` | A replica admits no write, token or not. |
| `carriesToken_iff` | The page carries the token only for a loopback peer and `Host`, on a loopback listener, unforwarded, with no origin listed off loopback. |
| `relay_iff` | The replay routes, which take no token, answer exactly a loopback peer with a loopback `Host`, no `Origin` and no proxy's header. |
| `counted_as_the_proxy_saw` | Behind a proxy on this machine a guess is counted against the block of the address the proxy names, whatever the client sent, whether the proxy extends the last `X-Forwarded-For` line or adds its own. |
| `same_block_iff`, `block_v4_iff` | An IPv6 client is counted by its /64, and an IPv4 one by its address and that address's IPv6 form, with nothing else. |
| `mapped_share_a_block` | Why IPv4 is told apart first: written as IPv6, every IPv4 address is in one /64, and one guesser would lock out all of them. |
| `guesses_a_day` | A block that never presents the token has at most 301 guesses compared with it in a day, whoever else is guessing. |
| `a_proxy_was_let_in`, `the_client_chose` | Why a proxy's headers are read, and why from the last line: a proxied request opened the replay routes, and a client chose the address it was counted as. |

## What is trusted

- **That the model is the code.** Nothing here proves it; `lean_keys` checks it
  on 50 000 inputs per run, the snapshot `lean_tests` on 4 000 restores of
  real bundles, and the engine's on every read of 40 random scenarios — commits,
  retention, reopens, crashes between unlinks, format-1 upgrades, restores and
  replicated batches whose sequence jumps — 200 WAL scenarios under armed
  faults, 4 000 feeds a socket garbles, 20 000 edge plans, including edge values, mangled keys
  and noise, 1 800 rows under 300 random predicates, each run with and without `NOT`, and
  20 000 patterns and 5 000 rule sets read from a `robots.txt`, 10 000 diffs
  whose content lines read like headers, 20 000 each of dates, day numbers
  and instants, 20 000 each of v4 and v6 addresses, 20 000 integer operations, 10 000
  sums, 20 000 integers against floats, 20 000 pairs of values, 5 000 `RETURN`s
  run over a real graph, 20 000 each of nearest-`k` cuts and filtered rankings,
  20 000 each of orders, of cycles found, of shortest paths and of
  components, 20 000 tasks' diverging runs,
  1 000 histories of a plane's counters,
  20 000 event streams, 20 000 tool names, 5 000 group
  replays, 20 000 replay keys and 5 000 conversations' call ids, and
  20 000 JSON values, 20 000 each of servers, requests, forwarded headers and
  addresses at the auth gate, and 1 000 runs of 60 guesses
  (`DRSG_LEAN_CASES`, `DRSG_LEAN_SEED` to replay). The engine's test
  compares every snapshot it admits against the newest version in the history
  the store stands for, which the theorems prove the model returns; it does not
  see the runs or the floor themselves, and it restores with the engine calls
  `Database::restore` makes rather than through it. A disagreement names the
  request and both answers.
- **That a body starting with byte 0 is a manifest whose next byte is its
  format, and `[9]` is `End`.** That is postcard's encoding of `Frame`, which
  `the_model_reads_bodies_as_postcard_writes_them` pins.
- **That `lexLt` is Rust's slice order.** It is defined to be: lexicographic,
  a proper prefix first.
- **That a value expression is a leaf.** The predicate model reads a property,
  an arithmetic and a function alike as some value, as the compiler passes
  each through; it has no floats, so not the `NaN` an ordered comparison's
  negation drops, and `x IN [a, b]` is modelled as `x = a OR x = b`, which is
  how `truth.rs` compiles it.
- **That a hunk header's numbers and a path read back as written.** The diff
  model takes `side` and `trim` as given (`Sound`): that `side` reads the
  numbers a header is written with, and `trim` leaves a path and `/dev/null`
  alone. The test writes headers as git does, a length of one sometimes
  omitted, with a section heading after them.
- **That an instant's fields are what `epoch_ms_to_rfc3339` formats.** The
  model proves the fields, not the text; the test reads the text back into
  fields for years 0 through 9999, which `{year:04}` writes and `civil_date`
  reads, and checks that `rfc3339_to_epoch_ms` reads it back.
- **That std's address predicates are the ranges they document.**
  `classify_v4` calls `is_private`, `is_link_local` and the rest; the model
  spells each as the octet test std documents, and reads a mask test such as
  `s & 0xffc0 == 0xfe80` as the prefix it selects. The test draws addresses
  from each block, at its edges and just outside it, and in each of the six
  forms.
- **That `checked_*` is `None` exactly out of range, and a float sum is not
  exact.** The arithmetic model takes std's documented `checked_add` and the
  rest as the exact result when it fits; the sum model marks a float and
  computes nothing for it, so no theorem speaks for a float total, whose
  value depends on the order the rows are added in.
- **That `x as f64` rounds as IEEE round-to-nearest does.** The comparison
  theorems hold for any rounding with the three properties in `Rounding`: it
  never carries an integer across a float, it leaves an integer that is a
  float alone, and it keeps an `i64` within 2⁶³. Those are facts of IEEE
  rounding, not proved here; `exactRounding` shows they are consistent. The
  test does not rely on them: the oracle reads each float exactly from its bits
  and answers the exact comparison, and the test draws integers at the edges
  of `i64` against floats a few ulps either side of them.
- **That std's sort is stable, its ordered map and set hold one entry per tie,
  and `partial_cmp` orders two floats by value.** The tail model sorts with
  Lean's merge sort and finds a group by looking through them all. It takes the
  rows' values as given and does not model `sum` and `avg`; `Sum.lean` has the
  integer `sum`. `pages_join` is over one table: two queries for two pages
  order ties alike only while the graph is unchanged between them.
- **That `BinaryHeap` pops a greatest item, and a search answers the first of
  one ranking.** `kept_is_the_first` holds for any heap that does the first. The
  second is so of a scan; an index is approximate, and may miss a near vector.
  A test beside the model's compares the two on graphs small enough that the
  index reaches every vector. How a distance is computed is not modelled, only
  that it is never a NaN, which that test checks.
- **That a graph is its nodes, each once, and their edges among them.** That is
  what `Frame::build` makes of a scan. The cycles model holds the path and the
  colours as lists, where the code indexes arrays; the test compares whole
  answers, over graphs read through a stub, not a store. `cycles` does not
  report every cycle, and no theorem says it does.
- **That adding a weight never lowers a cost, nor parts two costs from their
  order.** The path theorems hold for any sum with those two properties, so not
  for a NaN or a negative weight, which `edge_weight` reads as 1. They are facts
  of rounded IEEE sums, not proved here; a test beside the model's tries them on
  costs at the edges of `f64`. The path test's weights are whole, so both sides
  add them exactly. A way whose finite weights add up past `f64` costs infinity.
- **That a counter's map is its non-zero counts.** The counters model reads a
  map as a function, an absent name as 0; the row drops a count that reaches
  zero and a scan writes none, and the test compares the two maps whole. It
  numbers without bound, where the code's counts are 64-bit; it takes a bulk
  load as a run of single mutations; and it starts from a new plane, or one
  whose row is already its scan, which `Database::init` makes of a row an
  older version wrote with a label counted twice.
- **That an event stream is UTF-8, and `trim` is Unicode's `White_Space`.** The
  event model reads characters, where `assemble` first replaces what is not
  UTF-8; it spells out the characters an event's name is trimmed of, and the
  test sends some of them. It stops at the events: what each format assembles
  from them is not modelled.
- **That a replay key's parts are what the readers made of the wire.** The key
  model starts from a canonical message. What a reader drops or joins on the way
  there, whitespace round a text or the text parts of one tool result, is not
  in the key by design, and a picture is keyed as the unmodelled part it was
  before media was read. An environment's parts are given as text. The hash is
  any function of 24 digits: the theorem names the collision rather than assume
  there is none.
- **That a JSON number is its text.** The JSON model holds a number as the text
  `serde_json` writes it as, so `1` and `1.0` are two values; that two numbers
  never share a text is `serde_json`'s claim, not proved here. The keys of an
  object are distinct, as its map holds them. The gate tests it with
  `serde_json/preserve_order` on: with the default map, sorted already, a
  missing sort would not show.
- **That a `robots.txt` path is ASCII.** The model compares characters, the
  code bytes; the two agree on ASCII, which the test sends, and a non-ASCII
  path reaches the fetcher percent-encoded.
- **That `validUtf8` is `String::from_utf8`.** The theorems take any validator;
  the oracle uses Lean's, and the test compares the two on every declaration
  it parses.
- **That the throttle remembers an address, and sees its guesses in the order
  of their clocks.** The model's table never fills; the server's holds 4096 blocks and
  then forgets the quietest, so a guesser with thousands of networks is
  bounded per network only until then. Guesses in flight together
  are read one at a time under one lock, which a test beside the throttle
  holds, but each reads its clock before it takes the lock, so a wait can
  start earlier by the time the guess spent waiting for it. The model takes a header's class
  (loopback or not, forwarded or not) as given; the test sends real `Host`,
  `Origin` and peer values of each class.
- **Lean's kernel and its three standard axioms** (`propext`,
  `Classical.choice`, `Quot.sound`), which `Drsg/Audit.lean` pins per theorem.
