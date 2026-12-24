import Drsg.Counters

/-!
Which recorded run a call belongs to under `pin-prefix:`: `bind`, `binding` and
`unbind` of `Relay` in `crates/dr-strange-web/src/replay.rs`.

Several agents replay one group of runs at once, and only the tool-call ids
tell them apart. An answer served from a run binds the ids it issued to that
run; an id two runs issued is clashed, and tells no agent apart from then on. A
later call sends ids back, and is held to a run when the bound ids among them
name that one run. The runs served so far are the ones a call held to none, or
to another, must keep out of.

The claims, over any answers served since the plane was last unbound: an id is
bound to a run exactly when that run issued it and no other did (`bound_iff`);
a call is held to a run exactly when it carries an id only that run issued, and
none only another did (`held_iff`); so neither the order the answers were
served in, nor the order the ids are read in, nor how often either is repeated,
changes the run (`order_does_not_matter`). Before the fix the first bound id
read decided, in the order of a hash set, and one call was held to either of
two runs (`first_id_decided`).

One call to `bind` holds the relay's lock from start to end, as `binding` and
`unbind` do, which is why each is one step here.
-/

namespace Drsg.Binding

open Counters (distinct)

/-- What the relay remembers of a plane: each id's run, the ids two runs
issued, and the runs served. -/
structure St where
  bound : Nat → Option Nat := fun _ => none
  clashed : Nat → Bool := fun _ => false
  taken : List Nat := []

/-- An answer served from `run`, with the ids it issued, or the plane unbound. -/
inductive Op where
  | bind (ids : List Nat) (run : Nat)
  | unbind

/-! ## The code -/

/-- One id of an answer from `run`. -/
def bindId (run : Nat) (s : St) (id : Nat) : St :=
  if s.clashed id then s
  else match s.bound id with
    | some other =>
      if other ≠ run then
        { s with
          bound := fun i => if i = id then none else s.bound i
          clashed := fun i => if i = id then true else s.clashed i }
      else { s with bound := fun i => if i = id then some run else s.bound i }
    | none => { s with bound := fun i => if i = id then some run else s.bound i }

/-- `bind` and `unbind`. -/
def step (s : St) : Op → St
  | .bind ids run => let s := ids.foldl (bindId run) s; { s with taken := s.taken ++ [run] }
  | .unbind => {}

/-- The relay after some operations. -/
def after (ops : List Op) : St := ops.foldl step {}

/-- `binding`'s run: the one run the bound ids name, if it is one. -/
def held (s : St) (ids : List Nat) : Option Nat :=
  match distinct (ids.filterMap s.bound) with
  | [r] => some r
  | _ => none

/-- `binding`'s other runs: those served, but the one held. -/
def avoid (s : St) (ids : List Nat) : List Nat :=
  (distinct s.taken).filter fun r => some r ≠ held s ids

/-! ## What it should be -/

/-- The answers served since the plane was last unbound. -/
def served : List Op → List (List Nat × Nat) :=
  List.foldl (fun h op => match op with
    | .bind ids run => h ++ [(ids, run)]
    | .unbind => []) []

/-- That an answer from `run` issued `id`. -/
def Issued (h : List (List Nat × Nat)) (id run : Nat) : Prop := ∃ ids, (ids, run) ∈ h ∧ id ∈ ids

/-- That `run` issued `id` and no other run did. -/
def Only (h : List (List Nat × Nat)) (id run : Nat) : Prop :=
  Issued h id run ∧ ∀ other, Issued h id other → other = run

/-! ## Proofs -/

/-- That the state is what a relation of ids to the runs that issued them says. -/
def Says (s : St) (I : Nat → Nat → Prop) : Prop :=
  (∀ id r, s.bound id = some r ↔ I id r ∧ ∀ o, I id o → o = r) ∧
  (∀ id, s.clashed id = true ↔ ∃ a b, a ≠ b ∧ I id a ∧ I id b)

/-- One id bound adds that run to the ones that issued it. -/
theorem bindId_says {s : St} {I : Nat → Nat → Prop} (h : Says s I) (run id : Nat) :
    Says (bindId run s id) (fun i r => I i r ∨ (i = id ∧ r = run)) := by
  obtain ⟨hb, hc⟩ := h
  -- What is said of any other id is as it was.
  have away : ∀ i, i ≠ id → (∀ r, (I i r ∨ (i = id ∧ r = run)) ↔ I i r) := by
    intro i hi r; simp [hi]
  by_cases hcl : s.clashed id = true
  · obtain ⟨a, b, hab, ha, hb'⟩ := (hc id).mp hcl
    have hs : bindId run s id = s := by simp [bindId, hcl]
    rw [hs]
    constructor
    · intro i r
      by_cases hi : i = id
      · subst hi
        constructor
        · intro h
          have := (hb i r).mp h
          exact absurd ((this.2 a ha).trans (this.2 b hb').symm) hab
        · rintro ⟨_, h⟩
          exact absurd ((h a (.inl ha)).trans (h b (.inl hb')).symm) hab
      · simp only [away i hi]; exact hb i r
    · intro i
      by_cases hi : i = id
      · subst hi
        exact ⟨fun _ => ⟨a, b, hab, .inl ha, .inl hb'⟩, fun _ => hcl⟩
      · simp only [away i hi]; exact hc i
  · have nc : ∀ a b, I id a → I id b → a = b := by
      intro a b ha hb'
      by_cases hab : a = b
      · exact hab
      · exact absurd ((hc id).mpr ⟨a, b, hab, ha, hb'⟩) hcl
    cases ho : s.bound id with
    | none =>
      have no : ∀ r, ¬ I id r := by
        intro r hr
        have := (hb id r).mpr ⟨hr, fun o ho => nc o r ho hr⟩
        simp [ho] at this
      have hs : bindId run s id =
          { s with bound := fun i => if i = id then some run else s.bound i } := by
        simp [bindId, hcl, ho]
      rw [hs]
      constructor
      · intro i r
        by_cases hi : i = id
        · subst hi; simp [no, eq_comm]
        · simp only [hi, ite_false, false_and, or_false]; exact hb i r
      · intro i
        by_cases hi : i = id
        · subst hi
          simp only [hcl, no, false_or, true_and]
          simp only [Bool.false_eq_true, false_iff]
          rintro ⟨a, b, hab, rfl, rfl⟩; exact hab rfl
        · simp only [away i hi]; exact hc i
    | some o =>
      have io := (hb id o).mp ho
      by_cases hr : o = run
      · subst hr
        have hs : bindId o s id =
            { s with bound := fun i => if i = id then some o else s.bound i } := by
          simp [bindId, hcl, ho]
        rw [hs]
        have same : ∀ i r, (I i r ∨ (i = id ∧ r = o)) ↔ I i r := by
          intro i r
          constructor
          · rintro (h | ⟨rfl, rfl⟩)
            · exact h
            · exact io.1
          · exact .inl
        simp only [same, Says]
        refine ⟨fun i r => ?_, hc⟩
        by_cases hi : i = id
        · subst hi; simp only [ite_true, ← hb, ho]
        · simp only [hi, ite_false]; exact hb i r
      · have hs : bindId run s id = { s with
            bound := fun i => if i = id then none else s.bound i
            clashed := fun i => if i = id then true else s.clashed i } := by
          simp [bindId, hcl, ho, hr]
        rw [hs]
        constructor
        · intro i r
          by_cases hi : i = id
          · subst hi
            simp only [ite_true, true_and]
            constructor
            · intro h; simp at h
            · rintro ⟨_, h⟩
              exact absurd ((h o (.inl io.1)).trans (h run (.inr rfl)).symm) hr
          · simp only [hi, ite_false, false_and, or_false]; exact hb i r
        · intro i
          by_cases hi : i = id
          · subst hi
            simp only [ite_true, true_iff, true_and]
            exact ⟨o, run, hr, .inl io.1, .inr rfl⟩
          · simp only [hi, ite_false, false_and, or_false]; exact hc i

/-- An answer's ids, one after another. -/
theorem ids_say (run : Nat) (ids : List Nat) : ∀ {s : St} {I : Nat → Nat → Prop}, Says s I →
    Says (ids.foldl (bindId run) s) (fun i r => I i r ∨ (i ∈ ids ∧ r = run)) := by
  induction ids with
  | nil => intro s I h; simpa using h
  | cons id ids ih =>
    intro s I h
    have := ih (bindId_says h run id)
    have e : (fun i r => (I i r ∨ (i = id ∧ r = run)) ∨ (i ∈ ids ∧ r = run)) =
        fun i r => I i r ∨ (i ∈ id :: ids ∧ r = run) := by
      funext i r; simp only [List.mem_cons, eq_iff_iff]
      constructor
      · rintro ((h | ⟨h, k⟩) | ⟨h, k⟩)
        · exact .inl h
        · exact .inr ⟨.inl h, k⟩
        · exact .inr ⟨.inr h, k⟩
      · rintro (h | ⟨h | h, k⟩)
        · exact .inl (.inl h)
        · exact .inl (.inr ⟨h, k⟩)
        · exact .inr ⟨h, k⟩
    rwa [e] at this

/-- Binding an answer's ids serves no run. -/
theorem ids_taken (run : Nat) (ids : List Nat) : ∀ s : St,
    (ids.foldl (bindId run) s).taken = s.taken := by
  induction ids with
  | nil => intro s; rfl
  | cons id ids ih =>
    intro s
    rw [List.foldl_cons, ih]
    unfold bindId
    split
    · rfl
    · split
      · split <;> rfl
      · rfl

/-- After any operations the state is what was served since the last unbind. -/
theorem after_says (ops : List Op) :
    Says (after ops) (Issued (served ops)) ∧ (after ops).taken = (served ops).map (·.2) := by
  suffices key : ∀ (s : St) (h : List (List Nat × Nat)), Says s (Issued h) → s.taken = h.map (·.2) →
      Says (ops.foldl step s) (Issued (ops.foldl (fun h op => match op with
        | .bind ids run => h ++ [(ids, run)]
        | .unbind => []) h)) ∧ (ops.foldl step s).taken = (ops.foldl (fun h op => match op with
        | .bind ids run => h ++ [(ids, run)]
        | .unbind => []) h).map (·.2) from
    key {} [] ⟨by simp [Issued], by simp [Issued]⟩ rfl
  induction ops with
  | nil => intro s h hs ht; exact ⟨hs, ht⟩
  | cons op ops ih =>
    intro s h hs ht
    cases op with
    | unbind => exact ih {} [] ⟨by simp [Issued], by simp [Issued]⟩ rfl
    | bind ids run =>
      refine ih _ _ ?_ ?_
      · have := ids_say run ids hs
        have e : (fun i r => Issued h i r ∨ (i ∈ ids ∧ r = run)) = Issued (h ++ [(ids, run)]) := by
          funext i r
          simp only [Issued, List.mem_append, List.mem_singleton, Prod.mk.injEq, eq_iff_iff]
          constructor
          · rintro (⟨l, hl, hi⟩ | ⟨hi, rfl⟩)
            · exact ⟨l, .inl hl, hi⟩
            · exact ⟨ids, .inr ⟨rfl, rfl⟩, hi⟩
          · rintro ⟨l, hl | ⟨rfl, rfl⟩, hi⟩
            · exact .inl ⟨l, hl, hi⟩
            · exact .inr ⟨hi, rfl⟩
        rw [e] at this
        exact this
      · simp [step, ids_taken, ht]

/-- An id is bound to a run exactly when that run, and no other, issued it. -/
theorem bound_iff (ops : List Op) (id r : Nat) :
    (after ops).bound id = some r ↔ Only (served ops) id r := (after_says ops).1.1 id r

/-- A list without repeats whose only member is `r` is `[r]`. -/
theorem singleton_iff {l : List Nat} (hn : l.Nodup) (r : Nat) :
    l = [r] ↔ r ∈ l ∧ ∀ x ∈ l, x = r := by
  constructor
  · rintro rfl; simp
  · rintro ⟨hm, h⟩
    match l, hn with
    | [], _ => simp at hm
    | [a], _ => simp [h a]
    | a :: b :: t, hn =>
      have := (h a (by simp)).trans (h b (by simp)).symm
      simp [this] at hn

/-- A call is held to a run exactly when it carries an id only that run issued,
and none that only another did. -/
theorem held_iff (ops : List Op) (ids : List Nat) (r : Nat) :
    held (after ops) ids = some r ↔ (∃ id ∈ ids, Only (served ops) id r) ∧
      ∀ id ∈ ids, ∀ other, Only (served ops) id other → other = r := by
  have h1 : held (after ops) ids = some r ↔ distinct (ids.filterMap (after ops).bound) = [r] := by
    unfold held
    split
    · next x hx => simp [hx]
    · next hx => simp; exact fun h => hx r h
  rw [h1, singleton_iff (Counters.distinct_nodup _)]
  simp only [Counters.mem_distinct, List.mem_filterMap, bound_iff]
  constructor
  · rintro ⟨h, k⟩; exact ⟨h, fun id hi o ho => k o ⟨id, hi, ho⟩⟩
  · rintro ⟨h, k⟩; exact ⟨h, fun o ⟨id, hi, ho⟩ => k id hi o ho⟩

/-- The runs kept out of are the ones served, but the one held. -/
theorem avoid_iff (ops : List Op) (ids : List Nat) (r : Nat) :
    r ∈ avoid (after ops) ids ↔
      (∃ issued, (issued, r) ∈ served ops) ∧ held (after ops) ids ≠ some r := by
  simp only [avoid, List.mem_filter, Counters.mem_distinct, (after_says ops).2, List.mem_map,
    decide_eq_true_eq]
  constructor
  · rintro ⟨⟨⟨l, _⟩, hm, rfl⟩, hne⟩; exact ⟨⟨l, hm⟩, hne ∘ Eq.symm⟩
  · rintro ⟨⟨l, hm⟩, hne⟩; exact ⟨⟨_, hm, rfl⟩, hne ∘ Eq.symm⟩

/-- The run depends only on which runs issued which ids and which ids the call
carries: not on the order of either, nor on repeats. -/
theorem order_does_not_matter (a b : List Op) (ids ids' : List Nat)
    (hs : ∀ id r, Issued (served a) id r ↔ Issued (served b) id r) (hi : ∀ i, i ∈ ids ↔ i ∈ ids') :
    held (after a) ids = held (after b) ids' := by
  have : ∀ r, held (after a) ids = some r ↔ held (after b) ids' = some r := by
    intro r; simp only [held_iff, Only, hs, hi]
  cases h : held (after a) ids with
  | some r => exact ((this r).mp h).symm
  | none =>
    cases k : held (after b) ids' with
    | none => rfl
    | some r => rw [(this r).mpr k] at h; simp at h

/-- The reader before the fix: the first bound id's run. -/
def first (s : St) (ids : List Nat) : Option Nat := (ids.filterMap s.bound).head?

/-- One call carrying ids of two runs was held to either, by which id was read
first; it is held to neither. -/
theorem first_id_decided :
    let s := after [.bind [1] 10, .bind [2] 20]
    first s [1, 2] = some 10 ∧ first s [2, 1] = some 20 ∧
      held s [1, 2] = none ∧ held s [2, 1] = none := by decide

end Drsg.Binding
