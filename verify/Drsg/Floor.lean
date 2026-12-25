import Drsg.Lsm

/-!
The floor below which `crates/dr-strange-core/src/storage/native/mod.rs`
refuses a snapshot, and why every snapshot it admits reads true.

A store holds versions (`runs`, the memtable and runs together), the newest
commit (`top`), and the reclaimed floor (`floor`, the `gc-floor` file). It
admits a snapshot `s` when the retention floor and the reclaimed floor are both
at or below `s`, and `s` is at or below `top` (`begin_read_at`). The truth is
the history the store stands for: every commit, or after a restore the
history of the store the snapshot came from.

`Sound` says reads at every snapshot from the reclaimed floor up are true. It
does not mention retention, so no retention, widened or not, readmits a
snapshot whose versions are gone (B15). Every step the engine takes keeps it:
a commit, a compaction, a reopen, a restore, and a replicated batch.
-/

namespace Drsg.Floor

open Drsg.Lsm

set_option linter.unusedSimpArgs false

/-- What the engine keeps across a reopen: its versions, newest commit and
reclaimed floor. -/
structure St where
  runs : List V
  floor : Nat
  top : Nat
  deriving DecidableEq, Repr

/-- Every snapshot from the floor to the newest commit reads as the history
`h` does. -/
def Sound (st : St) (h : List V) : Prop :=
  Unique st.runs ∧ (∀ v ∈ st.runs, v.seq ≤ st.top) ∧ (∀ v ∈ h, v.seq ≤ st.top) ∧
    st.floor ≤ st.top ∧
    ∀ k s, st.floor ≤ s → s ≤ st.top → value (look st.runs k s) = value (look h k s)

/-- The oldest snapshot retention keeps at `top`: everything when `keep` is 0
(`retention_floor`). -/
def retention (keep top : Nat) : Nat := if keep = 0 then 0 else top - keep

/-- Whether the engine admits a read at `s` under retention `keep`
(`begin_read_at` against `readable_floor`). -/
def admits (st : St) (keep s : Nat) : Prop := max (retention keep st.top) st.floor ≤ s ∧ s ≤ st.top

instance (st : St) (keep s : Nat) : Decidable (admits st keep s) := by
  unfold admits; infer_instance

/-- **B15.** Every snapshot admitted reads true, whatever the retention. -/
theorem admitted_reads_true {st : St} {h : List V} (hs : Sound st h) (keep : Nat) {s : Nat}
    (ha : admits st keep s) (k : Nat) : value (look st.runs k s) = value (look h k s) :=
  hs.2.2.2.2 k s (by have := ha.1; omega) ha.2

/-! ## Compaction and reopen -/

/-- Compaction at `m`: first the floor rises to `m` (`raise_reclaimed`), then
the runs are merged (`gc`). -/
def compact (st : St) (m : Nat) : St := ⟨gc st.runs m, max st.floor m, st.top⟩

/-- Raising the floor alone, as a crash between the two halves of a compaction
leaves it. -/
def raise (st : St) (f : Nat) : St := ⟨st.runs, max st.floor f, st.top⟩

theorem raise_sound {st : St} {h : List V} (hs : Sound st h) {f : Nat} (hf : f ≤ st.top) :
    Sound (raise st f) h := by
  obtain ⟨hu, hr, hh, hft, hread⟩ := hs
  exact ⟨hu, hr, hh, by simp [raise]; omega, fun k s h1 h2 => hread k s (by simp [raise] at h1; omega) h2⟩

theorem compact_sound {st : St} {h : List V} (hs : Sound st h) {m : Nat} (hm : m ≤ st.top) :
    Sound (compact st m) h := by
  obtain ⟨hu, hr, hh, hft, hread⟩ := hs
  have hsub : ∀ v ∈ gc st.runs m, v ∈ st.runs := fun v hv => (List.mem_filter.mp hv).1
  refine ⟨fun v hv w hw => hu v (hsub v hv) w (hsub w hw), fun v hv => hr v (hsub v hv), hh,
    by simp [compact]; omega, ?_⟩
  intro k s h1 h2
  simp only [compact] at h1 h2 ⊢
  rw [← hread k s (by omega) h2]
  rcases look_gc st.runs hu m s k (by omega) with he | ⟨hn, t, ht, htv, _⟩
  · rw [he]
  · rw [hn, ht]; simp [value, htv]

/-- A reopen keeps all of `St`, the floor included: it is a file. -/
def reopen (st : St) : St := st

/-- What the floor kept only in memory got wrong: compaction at 2 under a
one-commit window drops the version commit 1 wrote, and a reopen with no
retention admits commit 1 again, where the key reads as nothing. -/
theorem lost_floor_misreads :
    let rs : List V := [⟨0, 1, some 1⟩, ⟨0, 2, some 2⟩]
    retention 0 2 ≤ 1 ∧ value (look (gc rs 2) 0 1) = none ∧ value (look rs 0 1) = some 1 := by
  decide

/-! ## Commits, restores and replicated batches -/

/-- A batch landing at commit `c`: each key once, every version at `c`. -/
def Batch (b : List V) (c : Nat) : Prop := Unique b ∧ ∀ v ∈ b, v.seq = c

theorem pick_newer (x : Option V) (w : V) (h : ∀ v, x = some v → v.seq < w.seq) :
    pick x (some w) = some w := by
  cases x with
  | none => rfl
  | some v => simp [pick, h v rfl]

/-- With nothing above `t`, a read above `t` reads as one at `t`. -/
theorem look_le {a : List V} {t : Nat} (ha : ∀ v ∈ a, v.seq ≤ t) (k : Nat) {s : Nat}
    (hs : t ≤ s) : look a k s = look a k t := by
  induction a with
  | nil => rfl
  | cons x xs ih =>
    simp only [look]
    have hx := ha x (by simp)
    rw [ih (fun v hv => ha v (by simp [hv]))]
    have : (x.key = k ∧ x.seq ≤ s) ↔ (x.key = k ∧ x.seq ≤ t) := by omega
    simp only [this]

/-- A batch above `s` changes nothing a read at `s` sees. -/
theorem look_below (a b : List V) {s : Nat} (hb : ∀ v ∈ b, s < v.seq) (k : Nat) :
    look (a ++ b) k s = look a k s := by
  rw [look_append]
  cases hl : look b k s with
  | none => exact pick_none_right _
  | some w =>
    have ⟨hw, _, hws⟩ := look_some hl
    have := hb w hw; omega

/-- Two stores that read alike at `t` read alike at `c` once the same batch
lands above `t`. -/
theorem look_batch {a a' b : List V} {t c : Nat} (ha : ∀ v ∈ a, v.seq ≤ t)
    (ha' : ∀ v ∈ a', v.seq ≤ t) (hb : Batch b c) (htc : t < c) (k : Nat)
    (hk : value (look a k t) = value (look a' k t)) :
    value (look (a ++ b) k c) = value (look (a' ++ b) k c) := by
  rw [look_append, look_append, look_le ha k (by omega), look_le ha' k (by omega)]
  cases hl : look b k c with
  | none => rw [pick_none_right, pick_none_right, hk]
  | some w =>
    have hw := hb.2 w (look_some hl).1
    have below : ∀ {x : List V}, (∀ v ∈ x, v.seq ≤ t) → ∀ v, look x k t = some v → v.seq < w.seq :=
      fun hx v hv => by have := hx v (look_some hv).1; omega
    rw [pick_newer _ _ (below ha), pick_newer _ _ (below ha')]

theorem unique_append {a b : List V} {t c : Nat} (ha : Unique a) (hat : ∀ v ∈ a, v.seq ≤ t)
    (hb : Batch b c) (htc : t < c) : Unique (a ++ b) := by
  intro v hv w hw hk hs
  rcases List.mem_append.mp hv with hv | hv <;> rcases List.mem_append.mp hw with hw | hw
  · exact ha v hv w hw hk hs
  · have := hat v hv; have := hb.2 w hw; omega
  · have := hat w hw; have := hb.2 v hv; omega
  · exact hb.1 v hv w hw hk hs

/-- A batch lands at `c` and the floor stays (`durable_commit`). -/
def land (st : St) (b : List V) (c : Nat) : St := ⟨st.runs ++ b, st.floor, c⟩

/-- A commit: the batch lands at the next commit, and the history gains it. -/
theorem commit_sound {st : St} {h b : List V} (hs : Sound st h) (hb : Batch b (st.top + 1)) :
    Sound (land st b (st.top + 1)) (h ++ b) := by
  obtain ⟨hu, hr, hh, hft, hread⟩ := hs
  refine ⟨unique_append hu hr hb (by omega), ?_, ?_, by simp [land]; omega, ?_⟩
  · intro v hv; rcases List.mem_append.mp hv with hv | hv
    · have := hr v hv; simp [land]; omega
    · simp [land, hb.2 v hv]
  · intro v hv; rcases List.mem_append.mp hv with hv | hv
    · have := hh v hv; simp [land]; omega
    · simp [land, hb.2 v hv]
  · intro k s h1 h2
    simp only [land] at h1 h2 ⊢
    by_cases hst : s ≤ st.top
    · have above : ∀ v ∈ b, s < v.seq := fun v hv => by rw [hb.2 v hv]; omega
      rw [look_below _ _ above, look_below _ _ above]; exact hread k s h1 hst
    · have : s = st.top + 1 := by omega
      subst this
      exact look_batch hr hh hb (by omega) k (hread k st.top hft (Nat.le_refl _))

/-- A restore, or the batch a master's restore sends: it lands at `c`, and the
floor rises to `c` (`history_starts_now`, `apply_replicated`). -/
def jump (st : St) (b : List V) (c : Nat) : St := raise (land st b c) c

/-- A restore: the store now stands for the history `h'` the snapshot came
from, which it reads as at `c` and only there. -/
theorem restore_sound {st : St} {h' b : List V} {c : Nat} (hu : Unique st.runs)
    (hr : ∀ v ∈ st.runs, v.seq ≤ st.top) (hf : st.floor ≤ st.top) (hb : Batch b c) (htc : st.top < c)
    (hh : ∀ v ∈ h', v.seq ≤ c) (hc : ∀ k, value (look (st.runs ++ b) k c) = value (look h' k c)) :
    Sound (jump st b c) h' := by
  refine ⟨unique_append hu hr hb htc, ?_, hh, by simp [jump, raise, land]; omega, ?_⟩
  · intro v hv; rcases List.mem_append.mp hv with hv | hv
    · have := hr v hv; simp [jump, raise, land]; omega
    · simp [jump, raise, land, hb.2 v hv]
  · intro k s h1 h2
    simp only [jump, raise, land] at h1 h2 ⊢
    have : s = c := by omega
    subst this; exact hc k

/-- What a restore without the floor got wrong: the snapshot landed at commit
5, and a read at 3 saw an empty store where the source had a value. -/
theorem unfloored_restore_misreads :
    let h' : List V := [⟨0, 2, some 1⟩]
    let st : St := land ⟨[], 0, 0⟩ [⟨0, 5, some 1⟩] 5
    admits st 0 3 ∧ value (look st.runs 0 3) = none ∧ value (look h' 0 3) = some 1 := by
  decide

/-- A replicated batch at `c` (`apply_replicated`): the next commit lands as a
commit does, and a jump raises the floor to `c`. -/
def apply (st : St) (b : List V) (c : Nat) : St :=
  if st.top + 1 < c then jump st b c else land st b c

/-- **Replicas.** A master's sequence jumps only when it restores. A replica
that read as its master did applies the master's batch, and reads as its
master does after it: either a commit, or a restore it refuses below as the
master does. -/
theorem replica_sound {m r : St} {h h' b : List V} {c : Nat} (hm : Sound m h) (hr : Sound r h)
    (htop : r.top = m.top) (hb : Batch b c) (hc : m.top < c)
    (hnext : c = m.top + 1 → h' = h ++ b) (hjump : m.top + 1 < c → Sound (jump m b c) h') :
    Sound (apply r b c) h' := by
  unfold apply
  split
  · rename_i hlt
    obtain ⟨mu, mr, mh, mft, mread⟩ := hm
    obtain ⟨ru, rr, rh, rft, rread⟩ := hr
    have hj := hjump (by omega)
    refine restore_sound ru rr rft hb (by omega) (by have := hj.2.2.1; simpa [jump, raise, land] using this) ?_
    intro k
    have hmc := hj.2.2.2.2 k c (by simp [jump, raise, land]; omega) (by simp [jump, raise, land])
    simp only [jump, raise, land] at hmc
    rw [← hmc]
    rw [htop] at rr
    exact look_batch rr mr hb hc k
      (by rw [← htop, rread k r.top rft (Nat.le_refl _), htop]
          exact (mread k m.top mft (Nat.le_refl _)).symm)
  · rename_i hge
    have : c = r.top + 1 := by omega
    subst this
    rw [hnext (by omega)]
    exact commit_sound hr hb

/-- What a replica without the floor got wrong: commits 1 and 2 wrote `k`, the
master restored a snapshot and sent its batch at 10, and the replica read the
store the restore replaced at 2. -/
theorem unfloored_replica_misreads :
    let h' : List V := [⟨0, 3, some 3⟩, ⟨0, 10, some 3⟩]
    let st : St := land ⟨[⟨0, 1, some 1⟩, ⟨0, 2, some 2⟩], 0, 2⟩ [⟨0, 10, some 3⟩] 10
    admits st 0 2 ∧ value (look st.runs 0 2) = some 2 ∧ value (look h' 0 2) = none := by
  decide

end Drsg.Floor
