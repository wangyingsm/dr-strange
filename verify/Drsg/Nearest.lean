import Drsg.Order

/-!
The nearest `k`: `top_k` in `crates/dr-strange-core/src/storage/vector.rs`,
which every vector search ends in, and `ranked_live` in
`crates/dr-strange-core/src/api/cache/mod.rs`, which asks a search for more
until `k` of its hits may be answered.

`top_k` puts each item in a heap and, when the heap holds more than `k`, pops
its last. The claims: whichever way the heap is laid out, what is left is the
first `k` of all the items in order of distance, then id (`kept_is_the_first`);
so the order the items came in does not matter (`any_order_answers_alike`), and
fewer are the first of more (`fewer_are_the_first_of_more`). `ranked_live`
answers the first `k` a filter lets through, as if the filter had run before the
cut (`live_is_the_first_let_through`), and hits the filter drops cost no slot
when they rank last, so it need not ask for more (`dropped_last_costs_nothing`).
Before the fix items were compared by distance alone, and which of two tied
items was kept was up to the heap (`distance_alone_keeps_either`).
-/

namespace Drsg.Nearest

open Compare (F cmpI)
open Order (Pre lex lex_pre cmpI_pre line)

/-- An item: its distance and its id. -/
abbrev Item := F × Nat

/-- `HeapItem::cmp`: by distance, a zero of either sign alike, then by id. -/
def nearer (a b : Item) : Ordering :=
  (lex cmpI (line a.1) (line b.1)).then (cmpI a.2 b.2)

theorem nearer_pre : Pre nearer :=
  ((lex_pre cmpI_pre).on fun a : Item => line a.1).andThen (cmpI_pre.on fun a : Item => (a.2 : Int))

/-- Two items tie only when they have one id. -/
theorem nearer_id {a b : Item} (h : nearer a b = .eq) : a.2 = b.2 := by
  have := (Compare.cmpI_eq _ _).1 ((Order.then_eq _ _).1 h).2
  omega

/-- One item may stand before another. -/
def le (c : α → α → Ordering) (a b : α) : Bool := c a b != .gt

theorem le_trans {c : α → α → Ordering} (h : Pre c) (x y z : α) (h1 : le c x y) (h2 : le c y z) :
    le c x z := by
  simp only [le, bne_iff_ne, ne_eq] at *
  cases e : c x y with
  | lt => simp [(h.tri x y z).1 e h2]
  | eq => rw [(h.tri x y z).2 e]; exact h2
  | gt => exact absurd e h1

theorem le_total {c : α → α → Ordering} (h : Pre c) (x y : α) : le c x y || le c y x := by
  simp only [le, h.swap x y]
  cases c x y <;> rfl

theorem le_refl {c : α → α → Ordering} (h : Pre c) (x : α) : le c x x := by
  simp [le, h.refl]

/-- Items in order. -/
def sort (c : α → α → Ordering) (xs : List α) : List α := xs.mergeSort (le c)

/-- One item put in a heap of at most `k`: with room it is kept; without, an
item no other stands after is popped. The heap's layout is any. -/
inductive Push (c : α → α → Ordering) (k : Nat) (h : List α) (x : α) (h' : List α) : Prop
  | room (p : h'.Perm (x :: h)) (fits : h.length < k)
  | pop (m : α) (p : (x :: h).Perm (m :: h')) (full : k ≤ h.length)
      (last : ∀ y ∈ x :: h, le c y m)

/-- The heap after a run of items. -/
inductive Kept (c : α → α → Ordering) (k : Nat) : List α → List α → Prop
  | nil : Kept c k [] []
  | push (r : Kept c k xs h) (s : Push c k h x h') : Kept c k (x :: xs) h'

/-- What is kept and what was popped: all the items, the kept ones first. -/
theorem kept_split {c : α → α → Ordering} (hc : Pre c) {k : Nat} {xs h : List α}
    (r : Kept c k xs h) : ∃ out, xs.Perm (h ++ out) ∧ h.length = min k xs.length ∧
      ∀ a ∈ h, ∀ b ∈ out, le c a b := by
  induction r with
  | nil => exact ⟨[], .refl _, by simp, by simp⟩
  | @push xs h x h' r s ih =>
    obtain ⟨out, p, len, ord⟩ := ih
    have total := p.length_eq
    simp only [List.length_append] at total
    cases s with
    | room q fits =>
      have : out = [] := List.eq_nil_of_length_eq_zero (by omega)
      subst this
      have ql := q.length_eq
      simp only [List.append_nil, List.length_cons] at *
      exact ⟨[], by simpa using (p.cons x).trans q.symm, by omega, by simp⟩
    | pop m q full last =>
      have ql := q.length_eq
      simp only [List.length_cons] at *
      refine ⟨m :: out, ?_, by omega, ?_⟩
      · exact ((p.cons x).trans (q.append_right out)).trans List.perm_middle.symm
      · intro a ha b hb
        have ha' : a ∈ x :: h := q.mem_iff.2 (List.mem_cons_of_mem _ ha)
        rcases List.mem_cons.1 hb with rfl | hb
        · exact last a ha'
        · rcases List.mem_cons.1 (q.mem_iff.2 (List.mem_cons_self ..)) with rfl | hm
          · exact ord a ((List.Perm.cons_inv q).mem_iff.2 ha) b hb
          · exact le_trans hc _ _ _ (last a ha') (ord m hm b hb)

/-- Items in order are one list, however they came, when only equal ones tie. -/
theorem sort_unique {c : α → α → Ordering} (hc : Pre c) {xs ys : List α} (p : xs.Perm ys)
    (anti : ∀ a ∈ xs, ∀ b ∈ xs, c a b = .eq → a = b) (o : ys.Pairwise fun a b => le c a b) :
    sort c xs = ys := by
  have q : (sort c xs).Perm xs := List.mergeSort_perm xs _
  refine List.Perm.eq_of_pairwise (le := fun a b => le c a b) ?_
    (List.pairwise_mergeSort (le_trans hc) (le_total hc) xs) o (q.trans p)
  intro a b ha hb h1 h2
  refine anti a (q.mem_iff.1 ha) b (p.mem_iff.2 hb) ?_
  simp only [le, hc.swap a b, bne_iff_ne, ne_eq] at h1 h2
  cases e : c a b <;> simp_all

/-- No two items have one id. -/
def Apart (xs : List Item) : Prop := ∀ a ∈ xs, ∀ b ∈ xs, a.2 = b.2 → a = b

/-- `top_k`: whatever the heap's layout, what it keeps, sorted, is the first `k`
of all the items sorted. -/
theorem kept_is_the_first {k : Nat} {xs h : List Item} (ids : Apart xs)
    (r : Kept nearer k xs h) : sort nearer h = (sort nearer xs).take k := by
  obtain ⟨out, p, len, ord⟩ := kept_split nearer_pre r
  have ps : (sort nearer h).Perm h := List.mergeSort_perm h _
  have po : (sort nearer out).Perm out := List.mergeSort_perm out _
  have sorted : (sort nearer h ++ sort nearer out).Pairwise fun a b => le nearer a b := by
    refine List.pairwise_append.2
      ⟨List.pairwise_mergeSort (le_trans nearer_pre) (le_total nearer_pre) h,
        List.pairwise_mergeSort (le_trans nearer_pre) (le_total nearer_pre) out, ?_⟩
    intro a ha b hb
    exact ord a (ps.mem_iff.1 ha) b (po.mem_iff.1 hb)
  have whole := sort_unique nearer_pre (p.trans (ps.symm.append po.symm))
    (fun a ha b hb e => ids a ha b hb (nearer_id e)) sorted
  have hl : (sort nearer h).length = h.length := ps.length_eq
  have total := p.length_eq
  simp only [List.length_append] at total
  rw [whole]
  by_cases hk : k ≤ xs.length
  · rw [List.take_left' (by omega)]
  · have : out = [] := List.eq_nil_of_length_eq_zero (by omega)
    subst this
    simp only [sort, List.mergeSort_nil, List.append_nil]
    exact (List.take_of_length_le (by simp only [sort] at hl; omega)).symm

/-- `top_k`, as the first `k` in order. -/
def topK (k : Nat) (xs : List Item) : List Item := (sort nearer xs).take k

/-- The order the items came in does not change the answer. -/
theorem any_order_answers_alike {xs ys : List Item} (k : Nat) (ids : Apart xs) (p : xs.Perm ys) :
    topK k xs = topK k ys := by
  unfold topK
  rw [sort_unique nearer_pre (p.trans (List.mergeSort_perm ys (le nearer)).symm)
    (fun a ha b hb e => ids a ha b hb (nearer_id e))
    (List.pairwise_mergeSort (le_trans nearer_pre) (le_total nearer_pre) ys)]
  rfl

/-- Asked for fewer, the answer is the first of the answer to more. -/
theorem fewer_are_the_first_of_more {j k : Nat} (h : j ≤ k) (xs : List Item) :
    topK j xs = (topK k xs).take j := by
  simp only [topK, List.take_take, Nat.min_eq_left h]

/-- `ranked_live` over a search that answers the first of `ranked`: ask for
`want`, drop what `keep` does not let through, and ask for four times as many
while `more` is allowed, hits are short and the search had as many as asked. -/
def live (ranked : List α) (keep : α → Bool) (more : Bool) (k want : Nat) (hw : k ≤ want) :
    List α :=
  let found := ranked.take want
  if h : k ≤ (found.filter keep).length ∨ more = false ∨ found.length < want then
    (found.filter keep).take k
  else live ranked keep more k (want * 4) (by omega)
termination_by ranked.length + 1 - want
decreasing_by
  have h1 := List.length_filter_le keep (ranked.take want)
  simp only [not_or, Nat.not_le, Nat.not_lt, found, List.length_take] at h h1
  omega

/-- Allowed to ask for more, it answers the first `k` let through, as if the
filter had run before the cut. -/
theorem live_is_the_first_let_through (ranked : List α) (keep : α → Bool) (k want : Nat)
    (hw : k ≤ want) : live ranked keep true k want hw = (ranked.filter keep).take k := by
  rw [live]
  dsimp only
  split
  · rename_i h
    rcases h with h | h | h
    · conv => rhs; rw [← List.take_append_drop want ranked, List.filter_append]
      rw [List.take_append_of_le_length h]
    · cases h
    · rw [List.length_take] at h
      rw [List.take_of_length_le (by omega : ranked.length ≤ want)]
  · exact live_is_the_first_let_through ranked keep k (want * 4) (by omega)
termination_by ranked.length + 1 - want
decreasing_by
  rename_i h
  have h1 := List.length_filter_le keep (ranked.take want)
  simp only [not_or, Nat.not_le, Nat.not_lt, List.length_take] at h h1
  omega

/-- Where every hit the filter drops ranks after every one it keeps, as one no
metric could score does, asking once is enough. -/
theorem dropped_last_costs_nothing (good bad : List α) (keep : α → Bool) (k : Nat)
    (hg : ∀ a ∈ good, keep a = true) (hb : ∀ b ∈ bad, keep b = false) :
    live (good ++ bad) keep false k k (Nat.le_refl k) = ((good ++ bad).filter keep).take k := by
  have nothing : ∀ n, (bad.take n).filter keep = [] := by
    intro n
    simp only [List.filter_eq_nil_iff, Bool.not_eq_true]
    exact fun b h => hb b (List.mem_of_mem_take h)
  have all : ∀ n, (good.take n).filter keep = good.take n := by
    intro n
    exact List.filter_eq_self.2 fun a h => hg a (List.mem_of_mem_take h)
  have hb' : bad.filter keep = [] := by simpa using nothing bad.length
  have hg' : good.filter keep = good := by simpa using all good.length
  rw [live]
  simp [List.take_append, List.filter_append, nothing, all, hb', hg', List.take_take]

/-- `HeapItem::cmp` before the fix: by distance alone. -/
def byDistance (a b : Item) : Ordering := lex cmpI (line a.1) (line b.1)

/-- Of two tied items, a heap of one could keep either. -/
theorem distance_alone_keeps_either (d : F) :
    Kept byDistance 1 [(d, 1), (d, 2)] [(d, 1)] ∧ Kept byDistance 1 [(d, 1), (d, 2)] [(d, 2)] := by
  have tie : ∀ i j, le byDistance (d, i) (d, j) := fun i j =>
    le_refl ((lex_pre cmpI_pre).on fun a : Item => line a.1) (d, i)
  have one : Kept byDistance 1 [(d, 2)] [(d, 2)] := .push .nil (.room (.refl _) (by simp))
  refine ⟨.push one (.pop (d, 2) (.swap ..) (by simp) ?_),
    .push one (.pop (d, 1) (.refl _) (by simp) ?_)⟩ <;>
  · intro y hy
    rcases List.mem_cons.1 hy with rfl | hy
    · exact tie ..
    · rw [List.mem_singleton.1 hy]; exact tie ..

end Drsg.Nearest
