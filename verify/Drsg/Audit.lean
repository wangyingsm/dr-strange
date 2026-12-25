import Drsg.Keys
import Drsg.Frames
import Drsg.Lsm
import Drsg.Floor
import Drsg.Wal
import Drsg.Follow
import Drsg.Sync
import Drsg.Truth
import Drsg.Robots
import Drsg.Hunks
import Drsg.Calendar
import Drsg.Guard
import Drsg.Sum
import Drsg.Compare
import Drsg.Order
import Drsg.Tail
import Drsg.Nearest
import Drsg.Cycles
import Drsg.Shortest
import Drsg.Components
import Drsg.Diverge
import Drsg.Counters
import Drsg.Sse
import Drsg.Tools
import Drsg.Binding
import Drsg.Canon
import Drsg.Json
import Drsg.Gate

/-!
The axioms each headline theorem rests on, pinned: Lean's three standard ones
and nothing else, so a `sorry`, a `native_decide` or a new `axiom` anywhere
beneath them fails the build.
-/

open Drsg Drsg.Keys

/-- info: 'Drsg.be_lt_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms be_lt_iff

/-- info: 'Drsg.unbe_be' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms unbe_be

/-- info: 'Drsg.be_unbe' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms be_unbe

/-- info: 'Drsg.scan_range_iff_prefix' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms scan_range_iff_prefix

/-- info: 'Drsg.Keys.parseNodeKey_nodeKey' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms parseNodeKey_nodeKey

/-- info: 'Drsg.Keys.parseAdjKey_adjKey' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms parseAdjKey_adjKey

/-- info: 'Drsg.Keys.labelIdxNode_labelIdxKey' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms labelIdxNode_labelIdxKey

/-- info: 'Drsg.Keys.parseHistoryKey_historyKey' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms parseHistoryKey_historyKey

/-- info: 'Drsg.Keys.nodeKey_of_parse' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms nodeKey_of_parse

/-- info: 'Drsg.Keys.adjKey_of_parse' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adjKey_of_parse

/-- info: 'Drsg.Keys.nodeKey_lt_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms nodeKey_lt_iff

/-- info: 'Drsg.Keys.labelIdxKey_lt_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms labelIdxKey_lt_iff

/-- info: 'Drsg.Keys.adjKey_lt_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adjKey_lt_iff

/-- info: 'Drsg.Keys.historyKey_lt_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms historyKey_lt_iff

/-- info: 'Drsg.Keys.plane_major' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms plane_major

/-- info: 'Drsg.Keys.adj_prefix_sound' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adj_prefix_sound

/-- info: 'Drsg.Keys.adj_scan_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adj_scan_exact

/-- info: 'Drsg.Keys.adj_typed_scan_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adj_typed_scan_exact

/-- info: 'Drsg.Keys.adj_typed_prefix_sound' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adj_typed_prefix_sound

/-- info: 'Drsg.Keys.meta_families_disjoint' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms meta_families_disjoint

/-- info: 'Drsg.Keys.parseDecl_declKey' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms parseDecl_declKey

/-- info: 'Drsg.Keys.parseDecl_nul_label_misreads' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms parseDecl_nul_label_misreads

/-- info: 'Drsg.Frames.readAll_stream' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Frames.readAll_stream

/-- info: 'Drsg.Frames.readAll_cut' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Frames.readAll_cut

/-- info: 'Drsg.Frames.restore_refuses_a_cut' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Frames.restore_refuses_a_cut

/-- info: 'Drsg.Frames.restore_accepts_the_whole' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Frames.restore_accepts_the_whole

/-- info: 'Drsg.Frames.restore_accepts_a_legacy_bundle' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Frames.restore_accepts_a_legacy_bundle

/-- info: 'Drsg.Frames.a_legacy_cut_restores' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Frames.a_legacy_cut_restores

/-- info: 'Drsg.Lsm.get_reverse' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Lsm.get_reverse

/-- info: 'Drsg.Lsm.open_order_ascends' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Lsm.open_order_ascends

/-- info: 'Drsg.Lsm.file_order_misreads' does not depend on any axioms -/
#guard_msgs in #print axioms Lsm.file_order_misreads

/-- info: 'Drsg.Lsm.look_gc' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Lsm.look_gc

/-- info: 'Drsg.Lsm.crash_after_unlinks' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Lsm.crash_after_unlinks

/-- info: 'Drsg.Lsm.newest_first_unlinks_resurrect' does not depend on any axioms -/
#guard_msgs in #print axioms Lsm.newest_first_unlinks_resurrect

/-- info: 'Drsg.Floor.admitted_reads_true' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Floor.admitted_reads_true

/-- info: 'Drsg.Floor.raise_sound' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Floor.raise_sound

/-- info: 'Drsg.Floor.compact_sound' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Floor.compact_sound

/-- info: 'Drsg.Floor.lost_floor_misreads' does not depend on any axioms -/
#guard_msgs in #print axioms Floor.lost_floor_misreads

/-- info: 'Drsg.Floor.commit_sound' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Floor.commit_sound

/-- info: 'Drsg.Floor.restore_sound' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Floor.restore_sound

/-- info: 'Drsg.Floor.unfloored_restore_misreads' does not depend on any axioms -/
#guard_msgs in #print axioms Floor.unfloored_restore_misreads

/-- info: 'Drsg.Floor.replica_sound' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Floor.replica_sound

/-- info: 'Drsg.Floor.unfloored_replica_misreads' does not depend on any axioms -/
#guard_msgs in #print axioms Floor.unfloored_replica_misreads

/-- info: 'Drsg.Wal.commit_inv' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms Wal.commit_inv

/-- info: 'Drsg.Wal.replay_after' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms Wal.replay_after

/-- info: 'Drsg.Wal.reopen_keeps' depends on axioms: [propext] -/
#guard_msgs in #print axioms Wal.reopen_keeps

/-- info: 'Drsg.Wal.torn_strands_later_commits' does not depend on any axioms -/
#guard_msgs in #print axioms Wal.torn_strands_later_commits

/-- info: 'Drsg.Wal.unsynced_replays_a_failed_commit' does not depend on any axioms -/
#guard_msgs in #print axioms Wal.unsynced_replays_a_failed_commit

/-- info: 'Drsg.Follow.read_prefix' depends on axioms: [propext] -/
#guard_msgs in #print axioms Follow.read_prefix

/-- info: 'Drsg.Follow.applied_gapless' depends on axioms: [propext] -/
#guard_msgs in #print axioms Follow.applied_gapless

/-- info: 'Drsg.Follow.skipping_feed_leaves_a_gap' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms Follow.skipping_feed_leaves_a_gap

/-- info: 'Drsg.Follow.skipping_reader_leaves_a_gap' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms Follow.skipping_reader_leaves_a_gap

/-- info: 'Drsg.Sync.diff_final' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sync.diff_final

/-- info: 'Drsg.Sync.sync_holds_the_facts' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sync.sync_holds_the_facts

/-- info: 'Drsg.Sync.relabel_lost_its_edges' does not depend on any axioms -/
#guard_msgs in #print axioms Sync.relabel_lost_its_edges

/-- info: 'Drsg.Truth.is_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Truth.is_exact

/-- info: 'Drsg.Truth.filter_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Truth.filter_exact

/-- info: 'Drsg.Truth.two_valued_keeps_unknown' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Truth.two_valued_keeps_unknown

/-- info: 'Drsg.Robots.matches_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Robots.matches_iff

/-- info: 'Drsg.Robots.allows_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Robots.allows_iff

/-- info: 'Drsg.Robots.leftmost_tail_refused' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Robots.leftmost_tail_refused

/-- info: 'Drsg.Hunks.hunks_render' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Hunks.hunks_render

/-- info: 'Drsg.Hunks.content_read_as_header' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Hunks.content_read_as_header

/-- info: 'Drsg.Calendar.from_to' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Calendar.from_to

/-- info: 'Drsg.Calendar.to_from' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Calendar.to_from

/-- info: 'Drsg.Calendar.written_reads_back' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Calendar.written_reads_back

/-- info: 'Drsg.Calendar.feb_30_was_march_2' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Calendar.feb_30_was_march_2

/-- info: 'Drsg.Guard.v4_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Guard.v4_iff

/-- info: 'Drsg.Guard.v6_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Guard.v6_iff

/-- info: 'Drsg.Guard.every_spelling_refused' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Guard.every_spelling_refused

/-- info: 'Drsg.Guard.translated_and_site_local_passed' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Guard.translated_and_site_local_passed

/-- info: 'Drsg.Sum.arith_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sum.arith_exact

/-- info: 'Drsg.Sum.sum_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sum.sum_exact

/-- info: 'Drsg.Sum.sum_perm' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sum.sum_perm

/-- info: 'Drsg.Sum.acc_fits_i128' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sum.acc_fits_i128

/-- info: 'Drsg.Sum.saturating_depends_on_order' does not depend on any axioms -/
#guard_msgs in #print axioms Sum.saturating_depends_on_order

/-- info: 'Drsg.Compare.cmp_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Compare.cmp_exact

/-- info: 'Drsg.Compare.partial_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Compare.partial_exact

/-- info: 'Drsg.Compare.rounded_alone_ties' does not depend on any axioms -/
#guard_msgs in #print axioms Compare.rounded_alone_ties

/-- info: 'Drsg.Order.cmp_pre' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Order.cmp_pre

/-- info: 'Drsg.Order.int_float' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Order.int_float

/-- info: 'Drsg.Order.filter_agrees' depends on axioms: [propext, Classical.choice] -/
#guard_msgs in #print axioms Order.filter_agrees

/-- info: 'Drsg.Order.same_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Order.same_iff

/-- info: 'Drsg.Order.content_parts_lists' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Order.content_parts_lists

/-- info: 'Drsg.Order.nan_last' depends on axioms: [propext, Classical.choice] -/
#guard_msgs in #print axioms Order.nan_last

/-- info: 'Drsg.Order.decode_real' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Order.decode_real

/-- info: 'Drsg.Order.total_order_parts_the_zeros' depends on axioms: [propext, Classical.choice] -/
#guard_msgs in #print axioms Order.total_order_parts_the_zeros

/-- info: 'Drsg.Tail.distinct_snoc' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms Tail.distinct_snoc

/-- info: 'Drsg.Tail.group_eq' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.group_eq

/-- info: 'Drsg.Tail.group_keeps' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms Tail.group_keeps

/-- info: 'Drsg.Tail.fold_count' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.fold_count

/-- info: 'Drsg.Tail.fold_collect' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.fold_collect

/-- info: 'Drsg.Tail.fold_best' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.fold_best

/-- info: 'Drsg.Tail.fold_distinct' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.fold_distinct

/-- info: 'Drsg.Tail.grouped_distinct' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.grouped_distinct

/-- info: 'Drsg.Tail.sort_ordered' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.sort_ordered

/-- info: 'Drsg.Tail.sort_perm' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.sort_perm

/-- info: 'Drsg.Tail.sort_stable' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.sort_stable

/-- info: 'Drsg.Tail.pages_join' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tail.pages_join

/-- info: 'Drsg.Tail.page_rest' depends on axioms: [propext] -/
#guard_msgs in #print axioms Tail.page_rest

/-- info: 'Drsg.Nearest.nearer_pre' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Nearest.nearer_pre

/-- info: 'Drsg.Nearest.kept_is_the_first' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Nearest.kept_is_the_first

/-- info: 'Drsg.Nearest.any_order_answers_alike' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Nearest.any_order_answers_alike

/-- info: 'Drsg.Nearest.fewer_are_the_first_of_more' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Nearest.fewer_are_the_first_of_more

/-- info: 'Drsg.Nearest.live_is_the_first_let_through' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Nearest.live_is_the_first_let_through

/-- info: 'Drsg.Nearest.dropped_last_costs_nothing' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Nearest.dropped_last_costs_nothing

/-- info: 'Drsg.Nearest.distance_alone_keeps_either' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Nearest.distance_alone_keeps_either

/-- info: 'Drsg.Cycles.every_node_is_placed' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.every_node_is_placed

/-- info: 'Drsg.Cycles.an_edge_climbs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.an_edge_climbs

/-- info: 'Drsg.Cycles.a_generation_is_a_depth' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.a_generation_is_a_depth

/-- info: 'Drsg.Cycles.no_edge_points_back' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.no_edge_points_back

/-- info: 'Drsg.Cycles.the_named_node_is_on_a_cycle' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.the_named_node_is_on_a_cycle

/-- info: 'Drsg.Cycles.ordered_iff_acyclic' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.ordered_iff_acyclic

/-- info: 'Drsg.Cycles.each_reported_is_a_cycle' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.each_reported_is_a_cycle

/-- info: 'Drsg.Cycles.none_iff_acyclic' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.none_iff_acyclic

/-- info: 'Drsg.Cycles.none_iff_ordered' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.none_iff_ordered

/-- info: 'Drsg.Cycles.fewer_are_the_first_of_more' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.fewer_are_the_first_of_more

/-- info: 'Drsg.Cycles.asked_for_none_it_proves_nothing' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Cycles.asked_for_none_it_proves_nothing

/-- info: 'Drsg.Shortest.the_answer_is_a_path' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Shortest.the_answer_is_a_path

/-- info: 'Drsg.Shortest.no_walk_costs_less' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Shortest.no_walk_costs_less

/-- info: 'Drsg.Shortest.none_iff_barred' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Shortest.none_iff_barred

/-- info: 'Drsg.Shortest.whole_laws' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Shortest.whole_laws

/-- info: 'Drsg.Components.one_component_iff_joined' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Components.one_component_iff_joined

/-- info: 'Drsg.Components.named_by_the_smallest' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Components.named_by_the_smallest

/-- info: 'Drsg.Components.every_node_once' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Components.every_node_once

/-- info: 'Drsg.Components.the_count_is_of_components' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Components.the_count_is_of_components

/-- info: 'Drsg.Diverge.no_fork_iff_alike' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Diverge.no_fork_iff_alike

/-- info: 'Drsg.Diverge.they_agree_until_the_fork' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Diverge.they_agree_until_the_fork

/-- info: 'Drsg.Diverge.branches_split_the_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Diverge.branches_split_the_runs

/-- info: 'Drsg.Diverge.every_line_is_true' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Diverge.every_line_is_true

/-- info: 'Drsg.Diverge.runs_part_where_they_first_differ' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Diverge.runs_part_where_they_first_differ

/-- info: 'Drsg.Diverge.no_run_is_lost' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Diverge.no_run_is_lost

/-- info: 'Drsg.Counters.counters_are_scan' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Counters.counters_are_scan

/-- info: 'Drsg.Counters.scan_counts' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Counters.scan_counts

/-- info: 'Drsg.Counters.never_clamped' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Counters.never_clamped

/-- info: 'Drsg.Counters.named_twice_counted_twice' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Counters.named_twice_counted_twice

/-- info: 'Drsg.Sse.lines_written' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sse.lines_written

/-- info: 'Drsg.Sse.every_stream' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sse.every_stream

/-- info: 'Drsg.Sse.endings_do_not_matter' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sse.endings_do_not_matter

/-- info: 'Drsg.Sse.events_written' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sse.events_written

/-- info: 'Drsg.Sse.bare_cr_ran_together' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Sse.bare_cr_ran_together

/-- info: 'Drsg.Tools.names_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tools.names_iff

/-- info: 'Drsg.Tools.agents_forms' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tools.agents_forms

/-- info: 'Drsg.Tools.anywhere_took_a_part' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tools.anywhere_took_a_part

/-- info: 'Drsg.Tools.overlap_was_missed' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tools.overlap_was_missed

/-- info: 'Drsg.Tools.two_servers' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Tools.two_servers

/-- info: 'Drsg.Binding.bound_iff' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms Binding.bound_iff

/-- info: 'Drsg.Binding.held_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Binding.held_iff

/-- info: 'Drsg.Binding.avoid_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Binding.avoid_iff

/-- info: 'Drsg.Binding.order_does_not_matter' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Binding.order_does_not_matter

/-- info: 'Drsg.Binding.first_id_decided' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Binding.first_id_decided

/-- info: 'Drsg.Canon.message_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Canon.message_exact

/-- info: 'Drsg.Canon.parts_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Canon.parts_exact

/-- info: 'Drsg.Canon.conversation_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Canon.conversation_exact

/-- info: 'Drsg.Canon.positions_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Canon.positions_iff

/-- info: 'Drsg.Canon.tags_alone_collide' does not depend on any axioms -/
#guard_msgs in #print axioms Canon.tags_alone_collide

/-- info: 'Drsg.Json.sorted_exact' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Json.sorted_exact

/-- info: 'Drsg.Json.unsorted_differ' depends on axioms: [propext] -/
#guard_msgs in #print axioms Json.unsorted_differ

/-- info: 'Drsg.Json.unescaped_collide' does not depend on any axioms -/
#guard_msgs in #print axioms Json.unescaped_collide

/-- info: 'Drsg.Gate.ctEq_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.ctEq_iff

/-- info: 'Drsg.Gate.admits_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.admits_iff

/-- info: 'Drsg.Gate.network_needs_the_token' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.network_needs_the_token

/-- info: 'Drsg.Gate.tokenless_is_local' depends on axioms: [propext] -/
#guard_msgs in #print axioms Gate.tokenless_is_local

/-- info: 'Drsg.Gate.a_replica_only_reads' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.a_replica_only_reads

/-- info: 'Drsg.Gate.carriesToken_iff' depends on axioms: [propext] -/
#guard_msgs in #print axioms Gate.carriesToken_iff

/-- info: 'Drsg.Gate.relay_iff' depends on axioms: [propext] -/
#guard_msgs in #print axioms Gate.relay_iff

/-- info: 'Drsg.Gate.a_proxy_was_let_in' does not depend on any axioms -/
#guard_msgs in #print axioms Gate.a_proxy_was_let_in

/-- info: 'Drsg.Gate.counted_as_the_proxy_saw' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.counted_as_the_proxy_saw

/-- info: 'Drsg.Gate.the_client_chose' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.the_client_chose

/-- info: 'Drsg.Gate.others_are_untouched' depends on axioms: [propext] -/
#guard_msgs in #print axioms Gate.others_are_untouched

/-- info: 'Drsg.Gate.the_token_clears' depends on axioms: [propext] -/
#guard_msgs in #print axioms Gate.the_token_clears

/-- info: 'Drsg.Gate.compared_cost' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.compared_cost

/-- info: 'Drsg.Gate.guesses_a_day' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.guesses_a_day

/-- info: 'Drsg.Gate.same_block_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.same_block_iff

/-- info: 'Drsg.Gate.block_v4_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.block_v4_iff

/-- info: 'Drsg.Gate.mapped_share_a_block' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Gate.mapped_share_a_block
