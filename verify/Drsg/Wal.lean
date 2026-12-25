/-!
The write-ahead log of `crates/dr-strange-core/src/storage/native/mod.rs`:
what a commit appends, what a failed append leaves, and what replay reads back.

The log is a list of whole records and torn junk. Replay reads whole records
from the start and stops at the first junk (`replay`, `record_at`). A commit
appends its record and fsyncs it (`append_durably`). A failed write or fsync is
cut back to where the record began (`rollback`); if that cut fails too, the log
is marked broken and every later write is refused until a reopen, whose replay
settles what the log holds. The engine's test seams fail each step once
(`wal_torn_fault`, `wal_fsync_fault`, `wal_rollback_fault`), and they stay
armed until a step trips them.

The model keeps one more thing the engine does not: `acked`, every commit
reported as committed since the log was last replayed.
-/

namespace Drsg.Wal

set_option linter.unusedSimpArgs false

/-- One stretch of the log: a whole record of commit `n`, or a torn one. -/
inductive Chunk where
  | whole (n : Nat)
  | junk
  deriving DecidableEq, Repr

/-- The commits replay reads: whole records up to the first torn one. -/
def replay : List Chunk → List Nat
  | [] => []
  | .whole n :: w => n :: replay w
  | .junk :: _ => []

/-- The log, the broken mark, the armed seams, and what was acknowledged. -/
structure W where
  wal : List Chunk
  broken : Bool
  torn : Bool
  fsync : Bool
  roll : Bool
  acked : List Nat
  deriving DecidableEq, Repr

/-- A log freshly opened over `ns`: nothing armed, nothing broken. -/
def opened (ns : List Nat) : W := ⟨ns.map .whole, false, false, false, false, ns⟩

/-- Commit `n` after arming the seams `t`, `f`, `r`: the new state, and
whether the commit was reported as committed. -/
def commit (w : W) (n : Nat) (t f r : Bool) : W × Bool :=
  let w := { w with torn := w.torn || t, fsync := w.fsync || f, roll := w.roll || r }
  if w.broken then (w, false)
  else if w.torn then
    if w.roll then ({ w with torn := false, roll := false, broken := true, wal := w.wal ++ [.junk] }, false)
    else ({ w with torn := false }, false)
  else if w.fsync then
    if w.roll then ({ w with fsync := false, roll := false, broken := true, wal := w.wal ++ [.whole n] }, false)
    else ({ w with fsync := false }, false)
  else ({ w with wal := w.wal ++ [.whole n], acked := w.acked ++ [n] }, true)

/-- A reopen: what replay reads becomes the store, with fresh seams. -/
def reopen (w : W) : W := opened (replay w.wal)

/-- The log holds the acknowledged commits, whole; once broken, it may also
end in the torn or unsynced record of the one commit whose cut failed. -/
def Inv (w : W) : Prop :=
  (w.broken = false → w.wal = w.acked.map .whole) ∧
    (w.broken = true → w.wal = w.acked.map .whole ++ [.junk] ∨ ∃ n, w.wal = w.acked.map .whole ++ [.whole n])

theorem replay_wholes (ns : List Nat) : replay (ns.map .whole) = ns := by
  induction ns with
  | nil => rfl
  | cons n ns ih => simp [replay, ih]

theorem replay_junk (ns : List Nat) : replay (ns.map .whole ++ [.junk]) = ns := by
  induction ns with
  | nil => rfl
  | cons n ns ih => simp [replay, ih]

theorem opened_inv (ns : List Nat) : Inv (opened ns) := by
  simp [Inv, opened]

theorem commit_inv {w : W} (h : Inv w) (n : Nat) (t f r : Bool) : Inv (commit w n t f r).1 := by
  obtain ⟨hok, hbr⟩ := h
  unfold commit
  cases hb : w.broken
  · have hw := hok hb
    simp only [Bool.false_eq_true, ↓reduceIte]
    split
    · split <;> simp [Inv, hw, hb]
    · split
      · split <;> simp [Inv, hw, hb]
      · simp [Inv, hw, hb]
  · simp [Inv, hb, hbr hb]

/-- The commits replay reads from a log in `Inv`: exactly the acknowledged ones,
unless the log is broken, and then those and at most the one whose cut failed. -/
theorem replay_inv {w : W} (h : Inv w) :
    (w.broken = false → replay w.wal = w.acked) ∧
      (w.broken = true → replay w.wal = w.acked ∨ ∃ n, replay w.wal = w.acked ++ [n]) := by
  refine ⟨fun hb => by rw [h.1 hb, replay_wholes], fun hb => ?_⟩
  rcases h.2 hb with he | ⟨n, he⟩
  · left; rw [he, replay_junk]
  · right; refine ⟨n, ?_⟩; rw [he, ← List.map_singleton (f := Chunk.whole) (a := n), ← List.map_append, replay_wholes]

/-- One step a scenario takes: commit `n` with seams armed, or reopen. -/
inductive Step where
  | commit (n : Nat) (t f r : Bool)
  | reopen
  deriving DecidableEq, Repr

/-- Take a step. -/
def step (w : W) : Step → W
  | .commit n t f r => (commit w n t f r).1
  | .reopen => reopen w

/-- Take every step in turn. -/
def run (w : W) (ss : List Step) : W := ss.foldl step w

/-- **B3.** From any open, through any commits under any faults and any
reopens: replay reads every commit reported as committed, and no other — unless
a cut failed, and then at most that one commit besides. -/
theorem replay_after (ns : List Nat) (ss : List Step) :
    let w := run (opened ns) ss
    (w.broken = false → replay w.wal = w.acked) ∧
      (w.broken = true → replay w.wal = w.acked ∨ ∃ n, replay w.wal = w.acked ++ [n]) := by
  apply replay_inv
  suffices ∀ w, Inv w → Inv (run w ss) from this _ (opened_inv ns)
  induction ss with
  | nil => intro w h; exact h
  | cons s ss ih =>
    intro w h
    apply ih
    cases s with
    | commit n t f r => exact commit_inv h n t f r
    | reopen => exact opened_inv _

/-- A reopen keeps every acknowledged commit, in order. -/
theorem reopen_keeps (w : W) (h : Inv w) : w.acked <+: (reopen w).acked := by
  have := replay_inv h
  simp only [reopen, opened]
  cases hb : w.broken
  · rw [this.1 hb]; exact List.prefix_refl _
  · rcases this.2 hb with he | ⟨n, he⟩
    · rw [he]; exact List.prefix_refl _
    · rw [he]; exact List.prefix_append _ _

/-- The append before the rollback: a failed write or fsync left in place. -/
def unrolled (w : W) (n : Nat) (t f : Bool) : W × Bool :=
  if t then ({ w with wal := w.wal ++ [.junk] }, false)
  else if f then ({ w with wal := w.wal ++ [.whole n] }, false)
  else ({ w with wal := w.wal ++ [.whole n], acked := w.acked ++ [n] }, true)

/-- What a torn record left in place got wrong: the commit after it was
reported committed, and replay stopped before it. -/
theorem torn_strands_later_commits :
    let w := (unrolled (unrolled (opened []) 0 true false).1 1 false false).1
    w.acked = [1] ∧ replay w.wal = [] := by
  decide

/-- What an unsynced record left in place got wrong: the commit was reported
failed, and replay read it. -/
theorem unsynced_replays_a_failed_commit :
    let w := unrolled (opened []) 0 false true
    w.2 = false ∧ replay w.1.wal = [0] := by
  decide

end Drsg.Wal
