/-!
What a `serve --follow` replica applies of its master's commits: the master's
feed (`crates/dr-strange-web/src/server.rs`), the replica's socket reader
(`read_wal`) and forwarder (`forward_tail` in `crates/dr-strange-web/src/follow.rs`),
and its apply loop (`run_live_tail`).

A commit is its sequence. The master encodes each commit it makes for the feed,
and stops the feed at the first it cannot encode. On the way the socket may end,
close, fail, carry pings, or deliver a message that does not decode. The reader
forwards what decodes and stops at the first message that does not, or at a
close or an error. The forwarder drops what the restored snapshot already holds,
and the apply loop applies in order until the first batch it refuses.

The claim: what the replica applies is a prefix of the master's commits past
the snapshot, so it never applies a commit over a gap (B21).
-/

namespace Drsg.Follow

set_option linter.unusedSimpArgs false

/-- One WebSocket message as the replica reads it: a binary message that
decodes to a batch (`some`) or does not (`none`), a close, an error, or
anything else (a ping). -/
inductive Msg where
  | bin (b : Option Nat)
  | close
  | err
  | ping
  deriving DecidableEq, Repr

/-- The batches `read_wal` forwards: those that decode, up to the first message
that does not, or a close or an error. -/
def readWal : List Msg → List Nat
  | [] => []
  | .bin (some b) :: ms => b :: readWal ms
  | .bin none :: _ => []
  | .close :: _ => []
  | .err :: _ => []
  | .ping :: ms => readWal ms

/-- The master's feed: each commit with whether it encodes, sent up to the first
that does not. -/
def feed (cs : List (Nat × Bool)) : List Msg := (cs.takeWhile (·.2)).map fun c => .bin (some c.1)

/-- What reaches the replica of what was sent: a prefix of it, any message of
which may arrive undecodable, with pings between, and a close or an error, or
anything at all, after the end of what is passed. -/
inductive Garbled : List Msg → List Msg → Prop
  | done (sent) : Garbled sent []
  | stop (sent t rest) (ht : t = .close ∨ t = .err) : Garbled sent (t :: rest)
  | ping (sent r) : Garbled sent r → Garbled sent (.ping :: r)
  | pass (m sent r) : Garbled sent r → Garbled (m :: sent) (m :: r)
  | garble (m sent r) : Garbled (m :: sent) (.bin none :: r)

/-- The batches the forwarder hands on: those past the snapshot's cutover. -/
def forward (cut : Nat) (bs : List Nat) : List Nat := bs.filter (cut < ·)

/-- The reader forwards a prefix of what it would have forwarded from the
messages as sent. -/
theorem read_prefix {sent recv : List Msg} (h : Garbled sent recv) :
    readWal recv <+: readWal sent := by
  induction h with
  | done => exact List.nil_prefix
  | stop sent t rest ht => rcases ht with rfl | rfl <;> exact List.nil_prefix
  | ping sent r _ ih => exact ih
  | pass m sent r _ ih =>
    cases m with
    | bin b => cases b with
      | none => exact List.prefix_refl _
      | some b => exact List.prefix_cons_inj b |>.mpr ih
    | close => exact List.prefix_refl _
    | err => exact List.prefix_refl _
    | ping => exact ih
  | garble m sent r => exact List.nil_prefix

theorem read_feed (cs : List (Nat × Bool)) : readWal (feed cs) = (cs.takeWhile (·.2)).map (·.1) := by
  unfold feed
  generalize cs.takeWhile (·.2) = l
  induction l with
  | nil => rfl
  | cons c l ih => simp [readWal, ih]

theorem filter_prefix {p : Nat → Bool} {a b : List Nat} (h : a <+: b) : a.filter p <+: b.filter p := by
  obtain ⟨t, rfl⟩ := h
  rw [List.filter_append]; exact List.prefix_append _ _

/-- **B21.** Whatever the socket does to the feed, the replica applies a prefix
of the master's commits past the snapshot's cutover: never one over a gap. -/
theorem applied_gapless (cs : List (Nat × Bool)) (recv : List Msg) (h : Garbled (feed cs) recv)
    (cut : Nat) (applied : List Nat) (ha : applied <+: forward cut (readWal recv)) :
    applied <+: forward cut (cs.map (·.1)) := by
  refine ha.trans (filter_prefix ((read_prefix h).trans ?_))
  rw [read_feed]
  obtain ⟨t, ht⟩ : cs.takeWhile (·.2) <+: cs := List.takeWhile_prefix _
  exact ⟨t.map (·.1), by rw [← List.map_append, ht]⟩

/-- What a master that skipped a commit it could not encode got wrong: its
replica applied commit 3 without commit 2. -/
theorem skipping_feed_leaves_a_gap :
    let cs : List (Nat × Bool) := [(1, true), (2, false), (3, true)]
    readWal ((cs.filter (·.2)).map fun c => .bin (some c.1)) = [1, 3] ∧
      ¬ ([1, 3] <+: cs.map (·.1)) := by
  decide

/-- The reader as it was: a message it could not decode was skipped, and it
read on. -/
def readSkipping : List Msg → List Nat
  | [] => []
  | .bin (some b) :: ms => b :: readSkipping ms
  | .bin none :: ms => readSkipping ms
  | .close :: _ => []
  | .err :: _ => []
  | .ping :: ms => readSkipping ms

/-- What it got wrong: its replica applied commit 3 without commit 2. -/
theorem skipping_reader_leaves_a_gap :
    readSkipping [.bin (some 1), .bin none, .bin (some 3)] = [1, 3] ∧ ¬ ([1, 3] <+: [1, 2, 3]) := by
  decide

end Drsg.Follow
