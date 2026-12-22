/-!
The edge plan of an incremental sync (`diff_edges` in
`crates/dr-strange-llm/src/preprocess/sync.rs`) and what applying it leaves.

An edge is its key — source, type, destination — and its content. The tree
asserts some edges (`facts`, the first of a key counting); the plane holds
others (`standing`). Some nodes the fold deletes or re-creates, and deleting a
node takes every edge on it with it. The plan names edges to create and keys to
delete, and `apply_routed` applies it in that order: the node cascade, the edge
deletes, then the creates.

The claim: the plane then holds exactly what the tree asserts (B13).
-/

namespace Drsg.Sync

set_option linter.unusedSimpArgs false

/-- An edge's key: source, type, destination. -/
abbrev Key := Nat × Nat × Nat

/-- An edge: its endpoints and type, and its content. -/
structure E where
  src : Nat
  ty : Nat
  dst : Nat
  c : Nat
  deriving DecidableEq, Repr

/-- An edge's key. -/
def key (e : E) : Key := (e.src, e.ty, e.dst)

/-- Whether deleting the nodes `x` takes the edge with key `k`. -/
def touches (x : List Nat) (k : Key) : Bool := x.contains k.1 || x.contains k.2.2

/-- The content an edge list holds under `k`: the first of that key. -/
def at? (es : List E) (k : Key) : Option Nat := (es.find? (key · == k)).map (·.c)

/-- `diff_edges`: the edges to create and the keys to delete, from the facts
not yet `seen` and the standing edges not yet matched. -/
def diff (x : List Nat) : List E → List E → List Key → List E × List Key
  | [], st, _ => ([], (st.filter fun s => !touches x (key s)).map key)
  | f :: fs, st, seen =>
    if seen.contains (key f) then diff x fs st seen
    else
      let r := diff x fs (st.filter (key · != key f)) (key f :: seen)
      match st.find? (key · == key f) with
      | some s =>
        if touches x (key f) then (f :: r.1, r.2)
        else if s.c = f.c then r
        else (f :: r.1, key f :: r.2)
      | none => (f :: r.1, r.2)

/-- The edge under `k` once the plan is applied: the cascade over `x`, the
deletes, then the creates. -/
def final (st : List E) (x : List Nat) (cr : List E) (de : List Key) (k : Key) : Option Nat :=
  match cr.find? (key · == k) with
  | some e => some e.c
  | none => if touches x k || de.contains k then none else at? st k

theorem find_cons_ne {e : E} {es : List E} {k : Key} (h : key e ≠ k) :
    (e :: es).find? (key · == k) = es.find? (key · == k) :=
  List.find?_cons_of_neg (by simpa using h)

theorem find_cons_eq (e : E) (es : List E) : (e :: es).find? (key · == key e) = some e :=
  List.find?_cons_of_pos (by simp)

theorem find_filter_ne {st : List E} {kf k : Key} (h : k ≠ kf) :
    (st.filter (key · != kf)).find? (key · == k) = st.find? (key · == k) := by
  induction st with
  | nil => rfl
  | cons s st ih =>
    by_cases hs : key s = kf
    · rw [find_cons_ne (by rw [hs]; exact fun e => h e.symm), ← ih, List.filter_cons_of_neg (by simp [hs])]
    · rw [List.filter_cons_of_pos (by simpa using hs)]
      by_cases hk : key s = k
      · subst hk; rw [find_cons_eq, find_cons_eq]
      · rw [find_cons_ne hk, find_cons_ne hk, ih]

theorem find_none_of_keys {cr : List E} {k : Key} (h : ∀ e ∈ cr, key e ≠ k) :
    cr.find? (key · == k) = none := by
  rw [List.find?_eq_none]; intro e he; simpa using h e he

/-- The plan, step by step: what it creates is unseen, what it deletes was
standing, and applied over the standing edges it leaves each unseen key holding
what the facts assert. -/
theorem diff_final (x : List Nat) (fs st : List E) (seen : List Key) :
    let r := diff x fs st seen
    (∀ e ∈ r.1, key e ∉ seen) ∧ (∀ k ∈ r.2, ∃ s ∈ st, key s = k) ∧
      ∀ k, k ∉ seen → final st x r.1 r.2 k = at? fs k := by
  induction fs generalizing st seen with
  | nil =>
    refine ⟨by simp [diff], ?_, ?_⟩
    · intro k hk
      simp only [diff, List.mem_map, List.mem_filter] at hk
      obtain ⟨s, ⟨hs, _⟩, rfl⟩ := hk
      exact ⟨s, hs, rfl⟩
    · intro k _
      simp only [diff, final, List.find?_nil, at?]
      cases ht : touches x k
      · simp only [Bool.false_or]
        cases hd : ((st.filter fun s => !touches x (key s)).map key).contains k
        · simp only [Bool.false_eq_true, ↓reduceIte]
          cases hf : st.find? (key · == k) with
          | none => rfl
          | some s =>
            exfalso
            have hs := List.mem_of_find?_eq_some hf
            have hk : key s = k := by simpa using List.find?_some hf
            have : ((st.filter fun s => !touches x (key s)).map key).contains k = true := by
              simp only [List.contains_iff_mem, List.mem_map, List.mem_filter]
              exact ⟨s, ⟨hs, by rw [hk, ht]; rfl⟩, hk⟩
            rw [hd] at this; exact absurd this (by simp)
        · rfl
      · rfl
  | cons f fs ih =>
    simp only [diff]
    by_cases hseen : seen.contains (key f) = true
    · simp only [hseen, ↓reduceIte]
      obtain ⟨h1, h2, h3⟩ := ih st seen
      refine ⟨h1, h2, fun k hk => ?_⟩
      rw [h3 k hk]
      have : key f ≠ k := by intro e; apply hk; rw [← e]; simpa using hseen
      simp only [at?, find_cons_ne this]
    · simp only [hseen, Bool.false_eq_true, ↓reduceIte]
      have hfs : key f ∉ seen := by simpa using hseen
      obtain ⟨h1, h2, h3⟩ := ih (st.filter (key · != key f)) (key f :: seen)
      generalize diff x fs (st.filter (key · != key f)) (key f :: seen) = r at h1 h2 h3
      have hcr : ∀ e ∈ r.1, key e ≠ key f := fun e he h => h1 e he (by simp [h])
      have hde : ∀ k ∈ r.2, k ≠ key f := by
        intro k hk h
        obtain ⟨s, hs, hsk⟩ := h2 k hk
        simp only [List.mem_filter] at hs
        have := hs.2; rw [hsk, h] at this; simp at this
      have hst : ∀ k ∈ r.2, ∃ s ∈ st, key s = k := fun k hk => by
        obtain ⟨s, hs, hsk⟩ := h2 k hk
        exact ⟨s, (List.mem_filter.mp hs).1, hsk⟩
      have hseen' : ∀ e ∈ r.1, key e ∉ seen := fun e he h => h1 e he (List.mem_cons_of_mem _ h)
      -- Away from `key f`, the plan and the facts read as the recursive call's.
      have away : ∀ (cr : List E) (de : List Key) k, k ∉ seen → k ≠ key f →
          (cr = r.1 ∨ cr = f :: r.1) → (de = r.2 ∨ de = key f :: r.2) →
          final st x cr de k = at? (f :: fs) k := by
        intro cr de k hk hkf hcr' hde'
        have hfk : key f ≠ k := fun e => hkf e.symm
        have hat : at? (f :: fs) k = at? fs k := by simp only [at?, find_cons_ne hfk]
        rw [hat, ← h3 k (by simp [hk, hkf])]
        have hc : cr.find? (key · == k) = r.1.find? (key · == k) := by
          rcases hcr' with rfl | rfl
          · rfl
          · exact find_cons_ne hfk
        have hd : de.contains k = r.2.contains k := by
          rcases hde' with rfl | rfl
          · rfl
          · simp [hkf]
        simp only [final, hc, hd, at?, find_filter_ne hkf]
      -- At `key f`, the plan leaves the first fact's content.
      have here : ∀ (cr : List E) (de : List Key),
          (cr = r.1 ∨ cr = f :: r.1) → (de = r.2 ∨ de = key f :: r.2) →
          (cr = f :: r.1 ∨ (cr = r.1 ∧ de = r.2 ∧ at? st (key f) = some f.c ∧ touches x (key f) = false)) →
          final st x cr de (key f) = at? (f :: fs) (key f) := by
        intro cr de _ _ hw
        have hat : at? (f :: fs) (key f) = some f.c := by simp only [at?, find_cons_eq]; rfl
        rw [hat]
        rcases hw with rfl | ⟨rfl, rfl, hs, ht⟩
        · simp only [final, find_cons_eq]
        · have hn : r.1.find? (key · == key f) = none := find_none_of_keys hcr
          have hdn : r.2.contains (key f) = false := by
            simp only [List.contains_eq_any_beq, List.any_eq_false, beq_iff_eq]
            exact fun k hk => by intro e; exact hde k hk e.symm
          simp only [final, hn, ht, hdn, Bool.or_self, Bool.false_eq_true, ↓reduceIte, hs]
      cases hfind : st.find? (key · == key f) with
      | none =>
        refine ⟨fun e he => ?_, hst, fun k hk => ?_⟩
        · rcases List.mem_cons.mp he with rfl | he
          · exact hfs
          · exact hseen' e he
        · by_cases hkf : k = key f
          · subst hkf; exact here _ _ (Or.inr rfl) (Or.inl rfl) (Or.inl rfl)
          · exact away _ _ k hk hkf (Or.inr rfl) (Or.inl rfl)
      | some s =>
        have hsm : s ∈ st := List.mem_of_find?_eq_some hfind
        have hsk : key s = key f := by simpa using List.find?_some hfind
        simp only
        split
        · refine ⟨fun e he => ?_, hst, fun k hk => ?_⟩
          · rcases List.mem_cons.mp he with rfl | he
            · exact hfs
            · exact hseen' e he
          · by_cases hkf : k = key f
            · subst hkf; exact here _ _ (Or.inr rfl) (Or.inl rfl) (Or.inl rfl)
            · exact away _ _ k hk hkf (Or.inr rfl) (Or.inl rfl)
        · rename_i ht
          split
          · rename_i hc
            refine ⟨hseen', hst, fun k hk => ?_⟩
            by_cases hkf : k = key f
            · subst hkf
              refine here _ _ (Or.inl rfl) (Or.inl rfl) (Or.inr ⟨rfl, rfl, ?_, by simpa using ht⟩)
              simp [at?, hfind, hc]
            · exact away _ _ k hk hkf (Or.inl rfl) (Or.inl rfl)
          · refine ⟨fun e he => ?_, fun k hk => ?_, fun k hk => ?_⟩
            · rcases List.mem_cons.mp he with rfl | he
              · exact hfs
              · exact hseen' e he
            · rcases List.mem_cons.mp hk with rfl | hk
              · exact ⟨s, hsm, hsk⟩
              · exact hst k hk
            · by_cases hkf : k = key f
              · subst hkf; exact here _ _ (Or.inr rfl) (Or.inr rfl) (Or.inl rfl)
              · exact away _ _ k hk hkf (Or.inr rfl) (Or.inr rfl)

/-- **B13.** Applied over the standing edges, after the cascade over the nodes
the fold deletes or re-creates, the plan leaves every key holding exactly what
the tree asserts: an asserted edge on a re-created node included. -/
theorem sync_holds_the_facts (x : List Nat) (fs st : List E) (k : Key) :
    let r := diff x fs st []
    final st x r.1 r.2 k = at? fs k :=
  (diff_final x fs st []).2.2 k (by simp)

/-- The plan as it was: an edge asserted unchanged on a re-created node was
judged to stand and left alone. -/
def diffOld (x : List Nat) : List E → List E → List Key → List E × List Key
  | [], st, _ => ([], (st.filter fun s => !touches x (key s)).map key)
  | f :: fs, st, seen =>
    if seen.contains (key f) then diffOld x fs st seen
    else
      let r := diffOld x fs (st.filter (key · != key f)) (key f :: seen)
      match st.find? (key · == key f) with
      | some s => if s.c = f.c then r else (f :: r.1, key f :: r.2)
      | none => (f :: r.1, r.2)

/-- What it got wrong: node 0 is re-created, the cascade takes its edge, and
the edge the tree still asserts is not written back. -/
theorem relabel_lost_its_edges :
    let e : E := ⟨0, 0, 1, 7⟩
    let r := diffOld [0] [e] [e] []
    final [e] [0] r.1 r.2 (key e) = none ∧ at? [e] (key e) = some 7 := by
  decide

end Drsg.Sync
