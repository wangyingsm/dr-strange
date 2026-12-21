/-!
Reads across the runs of `crates/dr-strange-core/src/storage/native/mod.rs`,
the order `open` puts the runs in, and what a crash part-way through
compaction's unlinks leaves to read.

A version is a key, the commit that wrote it, and its value or a tombstone. A
run holds versions and the newest commit it was stamped with (`max_seq`). A read
of `k` at snapshot `s` asks the runs newest first, and the first holding a
version of `k` at or below `s` answers with its newest such (`committed_get`).
The truth it must return is the newest version of `k` at or below `s` among
everything committed.
-/

namespace Drsg.Lsm

set_option linter.unusedSimpArgs false

/-- One version of a key: the commit that wrote it, and its value, or `none`
for a tombstone. -/
structure V where
  key : Nat
  seq : Nat
  val : Option Nat
  deriving DecidableEq, Repr

/-- A run: its versions, and the commit it is stamped with (`max_seq`). -/
structure Run where
  vs : List V
  top : Nat
  deriving DecidableEq, Repr

/-- The newer of two candidates, the left one on a tie. -/
def pick : Option V → Option V → Option V
  | some v, some w => if v.seq < w.seq then some w else some v
  | none, y => y
  | some v, none => some v

theorem pick_none_right (x : Option V) : pick x none = x := by
  cases x <;> rfl

theorem pick_assoc (x y z : Option V) : pick (pick x y) z = pick x (pick y z) := by
  rcases x with _ | a <;> rcases y with _ | b <;> rcases z with _ | c
  all_goals simp only [pick, pick_none_right]
  all_goals try rfl
  · by_cases h1 : a.seq < b.seq <;> simp [h1]
  · by_cases h1 : a.seq < b.seq <;> by_cases h2 : b.seq < c.seq <;>
      by_cases h3 : a.seq < c.seq <;> simp [h1, h2, h3] <;> omega

theorem pick_cases (x y : Option V) : pick x y = x ∨ pick x y = y := by
  cases x <;> cases y <;> simp only [pick] <;> (try split) <;> simp

/-- The version of `k` a reader at `s` sees among `vs`: the newest at or below
`s`. -/
def look : List V → Nat → Nat → Option V
  | [], _, _ => none
  | v :: vs, k, s => pick (if v.key = k ∧ v.seq ≤ s then some v else none) (look vs k s)

theorem look_append (a b : List V) (k s : Nat) :
    look (a ++ b) k s = pick (look a k s) (look b k s) := by
  induction a with
  | nil => show look b k s = pick none (look b k s); cases look b k s <;> rfl
  | cons v vs ih => simp only [List.cons_append, look, ih, pick_assoc]

theorem look_some {vs : List V} {k s : Nat} {v : V} (h : look vs k s = some v) :
    v ∈ vs ∧ v.key = k ∧ v.seq ≤ s := by
  induction vs with
  | nil => simp [look] at h
  | cons x xs ih =>
    simp only [look] at h
    rcases pick_cases (if x.key = k ∧ x.seq ≤ s then some x else none) (look xs k s) with e | e
    · rw [e] at h; split at h
      · cases h; simp_all
      · simp at h
    · rw [e] at h; have := ih h; simp [this]

/-- A version of `k` at or below `s` means a read finds something. -/
theorem look_ne_none (xs : List V) (k s : Nat) (w : V) (hw : w ∈ xs) (hk : w.key = k)
    (hs : w.seq ≤ s) : look xs k s ≠ none := by
  induction xs with
  | nil => simp at hw
  | cons x xs ih =>
    simp only [look]
    rcases List.mem_cons.mp hw with rfl | hw'
    · simp only [hk, hs, and_self, ↓reduceIte]
      cases look xs k s <;> simp only [pick] <;> (try split) <;> simp
    · intro he
      rcases pick_cases (if x.key = k ∧ x.seq ≤ s then some x else none) (look xs k s) with e | e
      · rw [e] at he; split at he
        · simp at he
        · rename_i hx
          cases hl : look xs k s
          · exact ih hw' hl
          · rw [hl] at e; simp [pick, hx] at e
      · rw [e] at he; exact ih hw' he

/-- The version a read finds is the newest it could have found. -/
theorem look_max {vs : List V} {k s : Nat} {v : V} (h : look vs k s = some v)
    {w : V} (hw : w ∈ vs) (hk : w.key = k) (hs : w.seq ≤ s) : w.seq ≤ v.seq := by
  induction vs generalizing v with
  | nil => simp at hw
  | cons x xs ih =>
    simp only [look] at h
    rcases List.mem_cons.mp hw with rfl | hw'
    · cases hl : look xs k s with
      | none => rw [hl, pick_none_right] at h; simp_all
      | some u => rw [hl] at h; simp only [hk, hs, and_self, ↓reduceIte, pick] at h; split at h <;> (cases h; omega)
    · cases hl : look xs k s with
      | none => exact absurd hl (look_ne_none xs k s w hw' hk hs)
      | some u =>
        have hu := ih hl hw'
        rw [hl] at h
        split at h
        · simp only [pick] at h; split at h <;> (cases h; omega)
        · simp only [pick] at h; cases h; exact hu

/-- A version of `k` at or below `s` means a read finds one at least as new. -/
theorem look_ge {vs : List V} {k s : Nat} {w : V} (hw : w ∈ vs) (hk : w.key = k)
    (hs : w.seq ≤ s) : ∃ v, look vs k s = some v ∧ w.seq ≤ v.seq := by
  cases h : look vs k s with
  | none => exact absurd h (look_ne_none vs k s w hw hk hs)
  | some v => exact ⟨v, rfl, look_max h hw hk hs⟩

/-- No two versions of a key share a commit: each commit writes a key once. -/
def Unique (vs : List V) : Prop :=
  ∀ v ∈ vs, ∀ w ∈ vs, v.key = w.key → v.seq = w.seq → v = w

/-- A read over the runs, newest first (`committed_get`). -/
def get : List Run → Nat → Nat → Option V
  | [], _, _ => none
  | r :: rs, k, s =>
    match look r.vs k s with
    | some v => some v
    | none => get rs k s

/-- Every version of the runs, oldest run first. -/
def all (rs : List Run) : List V := (rs.map (·.vs)).flatten

/-- Runs oldest first: every version of an earlier run is older than every
version of a later one. Flushing the memtable leaves runs in this shape. -/
def Ascending (rs : List Run) : Prop :=
  rs.Pairwise fun a b => ∀ v ∈ a.vs, ∀ w ∈ b.vs, v.seq < w.seq

/-- Reading the runs newest first returns the newest visible version among them
all. -/
theorem get_reverse (rs : List Run) (h : Ascending rs) (k s : Nat) :
    get rs.reverse k s = look (all rs.reverse) k s := by
  have hp : rs.reverse.Pairwise fun a b => ∀ v ∈ a.vs, ∀ w ∈ b.vs, w.seq < v.seq := by
    rw [List.pairwise_reverse]; exact h.imp (fun hab v hv w hw => hab w hw v hv)
  clear h
  generalize rs.reverse = l at hp ⊢
  induction l with
  | nil => rfl
  | cons r rs ih =>
    rw [List.pairwise_cons] at hp
    simp only [get, all, List.map_cons, List.flatten_cons, look_append]
    cases hr : look r.vs k s with
    | none => simp only [pick]; exact ih hp.2
    | some v =>
      simp only
      cases hl : look (List.map (·.vs) rs).flatten k s with
      | none => rfl
      | some w =>
        have ⟨hw, _⟩ := look_some hl
        have ⟨hv, _⟩ := look_some hr
        obtain ⟨l, hl', hwb⟩ := List.mem_flatten.mp hw
        obtain ⟨b, hb, rfl⟩ := List.mem_map.mp hl'
        have := hp.1 b hb v hv w hwb
        simp only [pick]; split <;> first | rfl | omega

/-! ## B2: the order `open` puts the runs in -/

/-- How `open` orders the runs it finds: oldest first by their stamp, ties kept
in file order (`ssts.sort_by_key(|s| s.max_seq)`, a stable sort). -/
def openOrder (rs : List Run) : List Run := rs.mergeSort fun a b => decide (a.top ≤ b.top)

/-- A run as flushing or compaction writes it: not empty, and stamped with the
newest commit it holds. -/
def Stamped (r : Run) : Prop := (∃ v ∈ r.vs, v.seq = r.top) ∧ ∀ v ∈ r.vs, v.seq ≤ r.top

/-- Runs whose commits never interleave, in whatever order their files list
them. -/
def Apart (rs : List Run) : Prop :=
  rs.Pairwise fun a b =>
    (∀ v ∈ a.vs, ∀ w ∈ b.vs, v.seq < w.seq) ∨ (∀ v ∈ a.vs, ∀ w ∈ b.vs, w.seq < v.seq)

/-- **B2.** Whatever order the files list the runs in, `open` puts them oldest
first, so reads return the newest version. -/
theorem open_order_ascends (rs : List Run) (hs : ∀ r ∈ rs, Stamped r) (ha : Apart rs) :
    Ascending (openOrder rs) := by
  have hperm := List.mergeSort_perm rs (fun a b => decide (a.top ≤ b.top))
  have hsorted := List.pairwise_mergeSort (le := fun a b : Run => decide (a.top ≤ b.top))
    (by intro a b c h1 h2; simp at *; omega) (by intro a b; simp; omega) rs
  have happ : (openOrder rs).Pairwise fun a b =>
      (∀ v ∈ a.vs, ∀ w ∈ b.vs, v.seq < w.seq) ∨ (∀ v ∈ a.vs, ∀ w ∈ b.vs, w.seq < v.seq) :=
    hperm.symm.pairwise ha (fun h => h.elim (fun hA => Or.inr (fun v hv w hw => hA w hw v hv))
      (fun hB => Or.inl (fun v hv w hw => hB w hw v hv)))
  have hall : ∀ r ∈ openOrder rs, Stamped r := fun r hr => hs r (hperm.mem_iff.mp hr)
  unfold Ascending
  refine (hsorted.and happ).imp_of_mem ?_
  intro a b ha hb ⟨hle, hab⟩
  rcases hab with hab | hba
  · exact hab
  · obtain ⟨va, hva, hta⟩ := (hall a ha).1
    obtain ⟨vb, hvb, htb⟩ := (hall b hb).1
    have := hba va hva vb hvb
    simp at hle; omega

/-- What the order by file number got wrong: a rewritten old run, numbered
after a newer one, answered first. -/
theorem file_order_misreads :
    get [⟨[⟨0, 1, some 1⟩], 1⟩, ⟨[⟨0, 2, some 2⟩], 2⟩] 0 5 = some ⟨0, 1, some 1⟩ ∧
      look [⟨0, 1, some 1⟩, ⟨0, 2, some 2⟩] 0 5 = some ⟨0, 2, some 2⟩ := by
  decide

/-! ## B1: a crash between compaction's unlinks -/

/-- What a version reads as: its value, or nothing for a tombstone or no
version. -/
def value (o : Option V) : Option Nat := o.bind (·.val)

/-- Whether compaction at floor `f` keeps `v` among `vs` (`emit_group`):
everything above the floor, and the newest version at or below it, unless that
is a tombstone with nothing of its key above the floor. -/
def keeps (vs : List V) (f : Nat) (v : V) : Bool :=
  decide (f < v.seq) ||
    (decide (look vs v.key f = some v) &&
      !(decide (v.val = none) && vs.all fun w => decide (w.key ≠ v.key ∨ w.seq ≤ f)))

/-- The versions a compaction at floor `f` writes into the merged run. -/
def gc (vs : List V) (f : Nat) : List V := vs.filter (keeps vs f)

theorem look_sub {a b : List V} (hab : ∀ v ∈ b, v ∈ a) {k s : Nat} (h : look a k s = none) :
    look b k s = none := by
  cases hb : look b k s with
  | none => rfl
  | some w =>
    have ⟨hw, hk, hs⟩ := look_some hb
    obtain ⟨v, hv, _⟩ := look_ge (hab w hw) hk hs
    simp [h] at hv

/-- Two reads that find versions of the same key with the same commit found
the same version. -/
theorem look_same {a b : List V} (hu : Unique a) (hab : ∀ v ∈ b, v ∈ a) {k s : Nat} {v w : V}
    (hv : look a k s = some v) (hw : look b k s = some w) (hwv : v ∈ b) : w = v := by
  have ⟨hwm, hwk, hws⟩ := look_some hw
  have ⟨hvm, hvk, hvs⟩ := look_some hv
  have h1 := look_max hv (hab w hwm) hwk hws
  have h2 := look_max hw hwv hvk hvs
  exact hu w (hab w hwm) v hvm (by rw [hwk, hvk]) (by omega)

/-- At or above the floor, the merged run reads as everything did, except that
a key whose versions all lie at or below the floor and end in a tombstone may be
gone from it altogether. -/
theorem look_gc (vs : List V) (hu : Unique vs) (f s k : Nat) (hfs : f ≤ s) :
    look (gc vs f) k s = look vs k s ∨
      (look (gc vs f) k s = none ∧ ∃ t, look vs k s = some t ∧ t.val = none ∧
        ∀ w ∈ vs, w.key = k → w.seq ≤ f) := by
  have hsub : ∀ v ∈ gc vs f, v ∈ vs := fun v hv => (List.mem_filter.mp hv).1
  cases ht : look vs k s with
  | none => left; exact look_sub hsub ht
  | some t =>
    have ⟨htm, htk, hts⟩ := look_some ht
    have kept_same : t ∈ gc vs f → look (gc vs f) k s = some t := by
      intro hin
      obtain ⟨w, hw, _⟩ := look_ge hin htk hts
      rw [hw, look_same hu hsub ht hw hin]
    by_cases hf : f < t.seq
    · left; apply kept_same; simp [gc, keeps, hf, htm]
    · have htf : look vs k f = some t := by
        obtain ⟨u, hu', hle⟩ := look_ge htm htk (by omega : t.seq ≤ f)
        have ⟨hum, huk, hus⟩ := look_some hu'
        have := look_max ht hum huk (by omega)
        rw [hu', hu u hum t htm (by rw [huk, htk]) (by omega)]
      by_cases hlone : t.val = none ∧ ∀ w ∈ vs, w.key = k → w.seq ≤ f
      · right
        refine ⟨?_, t, rfl, hlone.1, hlone.2⟩
        cases hg : look (gc vs f) k s with
        | none => rfl
        | some w =>
          exfalso
          have ⟨hwm, hwk, hws⟩ := look_some hg
          have hkeep := (List.mem_filter.mp hwm).2
          have hwf := hlone.2 w (hsub w hwm) hwk
          have hwt : look vs w.key f = some w := by
            simp only [keeps, Bool.or_eq_true, decide_eq_true_eq, Bool.and_eq_true,
              Bool.not_eq_true'] at hkeep
            rcases hkeep with h | ⟨h, _⟩
            · omega
            · exact h
          have hwt' : w = t := by
            rw [hwk, htf] at hwt; exact (Option.some.inj hwt).symm
          subst hwt'
          have hall : (vs.all fun x => decide (x.key ≠ w.key ∨ x.seq ≤ f)) = true :=
            List.all_eq_true.mpr fun x hx => by
              by_cases hk : x.key = w.key
              · simp [hk, hlone.2 x hx (hk.trans htk)]
              · simp [hk]
          simp [keeps, hf, hlone.1, hall] at hkeep
          obtain ⟨_, x, hx, hxk, hxf⟩ := hkeep
          have := hlone.2 x hx (hxk.trans hwk)
          omega
      · left; apply kept_same
        refine List.mem_filter.mpr ⟨htm, ?_⟩
        simp [keeps, htk, htf]
        by_cases hv : t.val = none
        · right; right
          apply Classical.byContradiction
          intro hne
          exact hlone ⟨hv, fun w hw hk => by
            by_cases hlt : f < w.seq
            · exact absurd ⟨w, hw, hk, hlt⟩ hne
            · omega⟩
        · right; left; exact hv

/-- The merged run compaction writes: the survivors of `gc`, stamped with the
newest stamp of the runs merged. -/
def merged (rs : List Run) (f stamp : Nat) : Run := ⟨gc (all rs) f, stamp⟩

/-- **B1.** Compaction removes the merged runs oldest first. A crash after any
`j` of those unlinks leaves the newest `rs.drop j` beside the merged run, which
`open` reads first, and every read at or above the floor still returns what it
did before the compaction. -/
theorem crash_after_unlinks (rs : List Run) (hasc : Ascending rs)
    (htop : rs.Pairwise fun a b => a.top ≤ b.top) (hu : Unique (all rs))
    (f stamp : Nat) (hstamp : ∀ r ∈ rs, r.top ≤ stamp) (j k s : Nat) (hfs : f ≤ s) :
    openOrder (rs.drop j ++ [merged rs f stamp]) = rs.drop j ++ [merged rs f stamp] ∧
      value (get (merged rs f stamp :: (rs.drop j).reverse) k s) = value (look (all rs) k s) := by
  constructor
  · apply List.mergeSort_of_pairwise
    rw [List.pairwise_append]
    refine ⟨(htop.sublist (List.drop_sublist j rs)).imp (by simp), by simp, ?_⟩
    intro a ha b hb
    simp at hb; subst hb
    exact decide_eq_true (hstamp a (List.mem_of_mem_drop ha))
  · have hasc' : Ascending (rs.drop j) := hasc.sublist (List.drop_sublist j rs)
    have hrest : ∀ v ∈ all (rs.drop j).reverse, v ∈ all rs := by
      intro v hv
      simp only [all, List.mem_flatten, List.mem_map, List.mem_reverse] at hv ⊢
      obtain ⟨_, ⟨r, hr, rfl⟩, hvr⟩ := hv
      exact ⟨r.vs, ⟨r, List.mem_of_mem_drop hr, rfl⟩, hvr⟩
    simp only [get, merged]
    rcases look_gc (all rs) hu f s k hfs with he | ⟨hn, t, ht, htv, hlow⟩
    · cases hg : look (gc (all rs) f) k s with
      | some v => rw [← he, hg]
      | none =>
        rw [hg] at he
        simp only
        rw [get_reverse _ hasc', look_sub hrest he.symm, ← he]
    · rw [hn]
      simp only
      rw [get_reverse _ hasc', ht]
      cases hl : look (all (rs.drop j).reverse) k s with
      | none => simp [value, htv]
      | some w =>
        have ⟨hwm, hwk, hws⟩ := look_some hl
        -- t lies in the runs that remain: anything removed is older than w.
        have htin : t ∈ all (rs.drop j).reverse := by
          have ⟨htm, htk, hts⟩ := look_some ht
          have hle := look_max ht (hrest w hwm) hwk hws
          simp only [all, List.mem_flatten, List.mem_map, List.mem_reverse] at htm hwm ⊢
          obtain ⟨_, ⟨rt, hrt, rfl⟩, htr⟩ := htm
          obtain ⟨_, ⟨rw', hrw, rfl⟩, hwr⟩ := hwm
          refine ⟨rt.vs, ⟨rt, ?_, rfl⟩, htr⟩
          rw [← List.take_append_drop j rs, List.mem_append] at hrt
          rcases hrt with hrt | hrt
          · exfalso
            have hp := hasc
            rw [Ascending, ← List.take_append_drop j rs, List.pairwise_append] at hp
            have := hp.2.2 rt hrt rw' hrw t htr w hwr
            omega
          · exact hrt
        rw [look_same hu hrest ht hl htin]

/-- What removing the merged runs newest first got wrong: `k` is put, then
deleted, and compaction drops both; a crash after the two newest unlinks
leaves the put with nothing above it, and the deleted key reads again. -/
theorem newest_first_unlinks_resurrect :
    let rs : List Run := [⟨[⟨0, 1, some 1⟩], 1⟩, ⟨[⟨0, 2, none⟩], 2⟩, ⟨[⟨1, 3, some 1⟩], 3⟩]
    value (get [merged rs 3 3, ⟨[⟨0, 1, some 1⟩], 1⟩] 0 3) = some 1 ∧
      value (look (all rs) 0 3) = none := by
  decide

end Drsg.Lsm
