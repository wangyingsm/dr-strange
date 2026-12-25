/-!
The shortest path: `shortest_path` in
`crates/dr-strange-core/src/compute/algo.rs`, Dijkstra's algorithm over a heap
that may hold a node more than once. A node is its place in the scan, as in the code.

A path costs what adding its weights in turn, from zero, comes to. The model asks
of costs only what `Laws` says: they are in a total order between zero and a
top, adding never makes one less, and adding one weight to two costs keeps their
order. The sums of non-negative floats keep those laws though they round, so
nothing here needs an exact sum. The claims: a path answered runs along edges
from one end to the other, repeats no node, and costs what is answered
(`the_answer_is_a_path`); no walk costs less (`no_walk_costs_less`); and no path
is answered exactly when every walk costs the top (`none_iff_barred`), as one
over an edge of infinite weight does.
-/

namespace Drsg.Shortest

/-- What a cost is: a float that is not negative, `top` being infinity. -/
structure Costs (C : Type) where
  zero : C
  top : C
  add : C → C → C
  le : C → C → Bool

/-- Strictly less. -/
def Costs.less (k : Costs C) (a b : C) : Bool := !k.le b a

/-- What the algorithm needs of costs. -/
structure Laws (k : Costs C) : Prop where
  total : ∀ a b, k.le a b ∨ k.le b a
  trans : ∀ a b c, k.le a b → k.le b c → k.le a c
  least : ∀ a, k.le k.zero a
  most : ∀ a, k.le a k.top
  grows : ∀ a w, k.le a (k.add a w)
  mono : ∀ a b w, k.le a b → k.le (k.add a w) (k.add b w)

theorem Laws.refl {k : Costs C} (L : Laws k) (a : C) : k.le a a := (L.total a a).elim id id

theorem less_iff {k : Costs C} {a b : C} : k.less a b ↔ ¬ k.le b a := by simp [Costs.less]

theorem Laws.le_of_less {k : Costs C} (L : Laws k) {a b : C} (h : k.less a b) : k.le a b :=
  (L.total a b).resolve_right (less_iff.1 h)

/-- An edge as a node lists it: its target, its id and its weight. -/
abbrev Arc (C : Type) := Nat × Nat × C

/-- An entry of the heap: a cost, and the node reached at it. -/
abbrev Item (C : Type) := C × Nat

/-- `DijkstraState::cmp`: the lower cost first, then the lower node. -/
def ahead (k : Costs C) (a b : Item C) : Bool :=
  k.less a.1 b.1 || (k.le a.1 b.1 && decide (a.2 ≤ b.2))

/-- `BinaryHeap::pop`: the first item, and the others. -/
def pick (k : Costs C) (x : Item C) : List (Item C) → Item C × List (Item C)
  | [] => (x, [])
  | y :: ys =>
    let r := pick k y ys
    if ahead k x r.1 then (x, y :: ys) else (r.1, x :: r.2)

theorem pick_perm (k : Costs C) : ∀ (xs : List (Item C)) (x : Item C),
    (x :: xs).Perm ((pick k x xs).1 :: (pick k x xs).2)
  | [], _ => .refl _
  | y :: ys, x => by
    rw [pick]; dsimp only
    split
    · exact .refl _
    · exact ((pick_perm k ys y).cons x).trans (.swap ..)

theorem pick_first {k : Costs C} (L : Laws k) : ∀ (xs : List (Item C)) (x : Item C),
    ∀ z ∈ x :: xs, k.le (pick k x xs).1.1 z.1
  | [], x, z, h => by rw [List.mem_singleton.1 h]; exact L.refl _
  | y :: ys, x, z, h => by
    have ih := pick_first L ys y
    rw [pick]; dsimp only
    split
    · rename_i a
      have le : k.le x.1 (pick k y ys).1.1 := by
        simp only [ahead, Bool.or_eq_true, Bool.and_eq_true] at a
        rcases a with a | a
        · exact L.le_of_less a
        · exact a.1
      rcases List.mem_cons.1 h with rfl | h
      · exact L.refl _
      · exact L.trans _ _ _ le (ih z h)
    · rename_i a
      have le : k.le (pick k y ys).1.1 x.1 := by
        simp only [ahead, Bool.or_eq_true, not_or, less_iff] at a
        exact Decidable.byContradiction fun n => a.1 n
      rcases List.mem_cons.1 h with rfl | h
      · exact le
      · exact ih z h

/-- What the search knows: the least cost seen to each node, the node and edge
it came by, and the heap. -/
structure State (C : Type) where
  dist : Nat → C
  prev : Nat → Option (Nat × Nat)
  heap : List (Item C)

/-- One edge from `v`, reached at `c`: taken where it lowers its target's cost. -/
def improve (k : Costs C) (v : Nat) (c : C) (st : State C) (a : Arc C) : State C :=
  let lowered := k.add c a.2.2
  if k.less lowered (st.dist a.1) then
    { dist := fun x => if x = a.1 then lowered else st.dist x
      prev := fun x => if x = a.1 then some (v, a.2.1) else st.prev x
      heap := (lowered, a.1) :: st.heap }
  else st

/-- The loop: pop the first entry, stop at the target, pass over an entry a lower
cost has overtaken, and else follow the node's edges. -/
def run (k : Costs C) (adj : Nat → List (Arc C)) (t : Nat) : Nat → State C → State C
  | 0, st => st
  | fuel + 1, st =>
    match st.heap with
    | [] => st
    | x :: xs =>
      let p := pick k x xs
      let st := { st with heap := p.2 }
      if p.1.2 = t then st
      else if k.less (st.dist p.1.2) p.1.1 then run k adj t fuel st
      else run k adj t fuel ((adj p.1.2).foldl (improve k p.1.2 p.1.1) st)

/-- The way back from `j` by the nodes and edges it was reached by. -/
def trace (prev : Nat → Option (Nat × Nat)) : Nat → Nat → List Nat × List Nat
  | 0, j => ([j], [])
  | fuel + 1, j =>
    match prev j with
    | none => ([j], [])
    | some (p, e) =>
      let r := trace prev fuel p
      (j :: r.1, e :: r.2)

/-- How the search starts. -/
def start (k : Costs C) (s : Nat) : State C :=
  { dist := fun x => if x = s then k.zero else k.top, prev := fun _ => none, heap := [(k.zero, s)] }

/-- `shortest_path` from `s` to `t`: its nodes, its edges and its cost. -/
def shortest (k : Costs C) (adj : Nat → List (Arc C)) (nodes : List Nat) (s t : Nat) :
    Option (List Nat × List Nat × C) :=
  if s ∈ nodes ∧ t ∈ nodes then
    let st := run k adj t (1 + (nodes.map fun v => (adj v).length).sum) (start k s)
    if k.less (st.dist t) k.top then
      let r := trace st.prev (nodes.length + 1) t
      some (r.1.reverse, r.2.reverse, st.dist t)
    else none
  else none

/-- Each finished node was reached from one finished before it. -/
def Ordered (prev : Nat → Option (Nat × Nat)) : List Nat → Prop
  | [] => True
  | v :: ys => (∀ p e, prev v = some (p, e) → p ∈ ys) ∧ Ordered prev ys

theorem Ordered.congr {prev prev' : Nat → Option (Nat × Nat)} : ∀ {ds : List Nat},
    (∀ d ∈ ds, prev' d = prev d) → Ordered prev ds → Ordered prev' ds
  | [], _, _ => trivial
  | v :: ys, h, o =>
    ⟨fun p e hp => o.1 p e (by rw [← h v (List.mem_cons_self ..)]; exact hp),
      Ordered.congr (fun d hd => h d (List.mem_cons_of_mem _ hd)) o.2⟩

/-- What holds throughout: `done` are the nodes whose edges were followed, the
last first, and `todo` those edges of `v` still to follow. -/
structure Inv (k : Costs C) (adj : Nat → List (Arc C)) (nodes : List Nat) (s t : Nat)
    (st : State C) (done : List Nat) (v : Nat) (todo : List (Arc C)) : Prop where
  source : st.dist s = k.zero ∧ st.prev s = none
  above : ∀ x ∈ st.heap, k.le (st.dist x.2) x.1
  exact_ : ∀ x ∈ st.heap, k.le x.1 (st.dist x.2) → x.1 = st.dist x.2
  known : ∀ x ∈ st.heap, x.2 ∈ nodes ∧ (x.2 = s ∨ st.prev x.2 ≠ none)
  once : st.heap.Pairwise fun a b =>
    a.2 = b.2 → ¬ (k.le a.1 (st.dist a.2) ∧ k.le b.1 (st.dist b.2))
  live : ∀ x, x ∉ done → k.less (st.dist x) k.top → ∃ c, (c, x) ∈ st.heap ∧ k.le c (st.dist x)
  spent : ∀ x ∈ st.heap, x.2 ∈ done → ¬ k.le x.1 (st.dist x.2)
  low : ∀ u ∈ done, ∀ x ∈ st.heap, k.le (st.dist u) x.1
  edges : ∀ u ∈ done, ∀ a ∈ adj u, (u = v ∧ a ∈ todo) ∨ k.le (st.dist a.1) (k.add (st.dist u) a.2.2)
  back : ∀ j p e, st.prev j = some (p, e) →
    p ∈ done ∧ ∃ w, (j, e, w) ∈ adj p ∧ st.dist j = k.add (st.dist p) w
  unset : ∀ j, st.prev j = none → j = s ∨ st.dist j = k.top
  nodup : done.Nodup
  ordered : Ordered st.prev done
  reached : ∀ u ∈ done, u = s ∨ st.prev u ≠ none
  within : ∀ u ∈ done, u ∈ nodes
  away : t ∉ done
  last : ∀ u ∈ done, k.le (st.dist u) (st.dist v)

theorem Inv.improve {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)} {nodes done : List Nat}
    {s t v : Nat} {st : State C} {a : Arc C} {todo : List (Arc C)}
    (closed : ∀ u ∈ nodes, ∀ a ∈ adj u, a.1 ∈ nodes) (hv : v ∈ done) (ha : a ∈ adj v)
    (I : Inv k adj nodes s t st done v (a :: todo)) :
    Inv k adj nodes s t (improve k v (st.dist v) st a) done v todo ∧
      (Shortest.improve k v (st.dist v) st a).dist v = st.dist v ∧
      (Shortest.improve k v (st.dist v) st a).heap.length ≤ st.heap.length + 1 := by
  obtain ⟨j, e, w⟩ := a
  rw [Shortest.improve]; dsimp only
  split
  · rename_i lt
    have lt := less_iff.1 lt
    have under := L.le_of_less (less_iff.2 lt)
    have from_v := L.grows (st.dist v) w
    have notdone : j ∉ done := fun h => lt (L.trans _ _ _ (I.last j h) from_v)
    have ne : ∀ u ∈ done, u ≠ j := fun u h e => notdone (e ▸ h)
    have old : ∀ x ∈ st.heap, x.2 = j → ¬ k.le x.1 (k.add (st.dist v) w) := fun x hx e h =>
      lt (L.trans _ _ _ (e ▸ I.above x hx) h)
    have sj : s ≠ j := fun e => lt (by rw [← e, I.source.1]; exact L.least _)
    refine ⟨?_, by simp [ne v hv], by simp⟩
    constructor
    · simp [sj, I.source]
    · intro x hx
      rcases List.mem_cons.1 hx with rfl | hx
      · simpa using L.refl _
      · by_cases e : x.2 = j
        · simpa [e] using L.trans _ _ _ under (e ▸ I.above x hx)
        · simpa [e] using I.above x hx
    · intro x hx
      rcases List.mem_cons.1 hx with rfl | hx
      · simp
      · by_cases e : x.2 = j
        · simpa [e] using fun h => (old x hx e h).elim
        · simpa [e] using I.exact_ x hx
    · intro x hx
      rcases List.mem_cons.1 hx with rfl | hx
      · exact ⟨closed v (I.within v hv) _ ha, .inr (by simp)⟩
      · refine ⟨(I.known x hx).1, ?_⟩
        by_cases e : x.2 = j
        · right; simp [e]
        · simpa [e] using (I.known x hx).2
    · refine List.pairwise_cons.2 ⟨fun b hb e h => ?_, I.once.imp_of_mem fun {a b} ha _ h e => ?_⟩
      · have e : b.2 = j := e.symm
        exact old b hb e (by simpa [e] using h.2)
      · by_cases ea : a.2 = j
        · intro h
          exact old a ha ea (by simpa [ea] using h.1)
        · have eb : ¬ b.2 = j := e ▸ ea
          simpa [ea, eb] using h e
    · intro x hx h
      by_cases e : x = j
      · exact ⟨_, by rw [e]; exact List.mem_cons_self .., by simpa [e] using L.refl _⟩
      · obtain ⟨c, hc, h⟩ := I.live x hx (by simpa [e] using h)
        exact ⟨c, List.mem_cons_of_mem _ hc, by simpa [e] using h⟩
    · intro x hx hd
      rcases List.mem_cons.1 hx with rfl | hx
      · exact (notdone hd).elim
      · simpa [ne _ hd] using I.spent x hx hd
    · intro u hu x hx
      rcases List.mem_cons.1 hx with rfl | hx
      · simpa [ne u hu] using L.trans _ _ _ (I.last u hu) from_v
      · simpa [ne u hu] using I.low u hu x hx
    · intro u hu b hb
      simp only [ne u hu, ite_false]
      rcases I.edges u hu b hb with ⟨rfl, h⟩ | h
      · rcases List.mem_cons.1 h with rfl | h
        · right; simpa using L.refl _
        · exact .inl ⟨rfl, h⟩
      · right
        by_cases e : b.1 = j
        · simpa [e] using L.trans _ _ _ under (e ▸ h)
        · simpa [e] using h
    · intro x p e' h
      by_cases e : x = j
      · simp only [e, ite_true, Option.some.injEq, Prod.mk.injEq] at h
        obtain ⟨rfl, rfl⟩ := h
        exact ⟨hv, w, e ▸ ha, by simp [e, ne _ hv]⟩
      · simp only [e, ite_false] at h
        obtain ⟨hp, w', h1, h2⟩ := I.back x p e' h
        exact ⟨hp, w', h1, by simpa [e, ne p hp] using h2⟩
    · intro x h
      by_cases e : x = j
      · simp [e] at h
      · simpa [e] using I.unset x (by simpa [e] using h)
    · exact I.nodup
    · exact I.ordered.congr fun d hd => by simp [ne d hd]
    · intro u hu; simpa [ne u hu] using I.reached u hu
    · exact I.within
    · exact I.away
    · intro u hu; simpa [ne u hu, ne v hv] using I.last u hu
  · rename_i ge
    refine ⟨{ I with edges := fun u hu b hb => ?_ }, rfl, by omega⟩
    rcases I.edges u hu b hb with ⟨rfl, h⟩ | h
    · rcases List.mem_cons.1 h with rfl | h
      · right
        exact Decidable.byContradiction fun n => ge (less_iff.2 n)
      · exact .inl ⟨rfl, h⟩
    · exact .inr h

theorem Inv.follow {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)} {nodes done : List Nat}
    {s t v : Nat} (closed : ∀ u ∈ nodes, ∀ a ∈ adj u, a.1 ∈ nodes) (hv : v ∈ done) :
    ∀ (todo : List (Arc C)) (st : State C), (∀ a ∈ todo, a ∈ adj v) →
      Inv k adj nodes s t st done v todo →
      Inv k adj nodes s t (todo.foldl (Shortest.improve k v (st.dist v)) st) done v [] ∧
        (todo.foldl (Shortest.improve k v (st.dist v)) st).heap.length ≤
          st.heap.length + todo.length
  | [], _, _, I => ⟨I, Nat.le_refl _⟩
  | a :: todo, st, ha, I => by
    obtain ⟨I', same, len⟩ := I.improve L closed hv (ha a (List.mem_cons_self ..))
    have ih := Inv.follow L closed hv todo _ (fun b hb => ha b (List.mem_cons_of_mem _ hb)) I'
    rw [same] at ih
    rw [List.foldl_cons, List.length_cons]
    exact ⟨ih.1, by omega⟩

/-- What a pop leaves, whatever it popped, but for the node popped itself. -/
theorem Inv.popped {k : Costs C} {adj : Nat → List (Arc C)} {nodes done : List Nat}
    {s t v : Nat} {st : State C} {x : Item C} {rest : List (Item C)}
    (p : st.heap.Perm (x :: rest)) (I : Inv k adj nodes s t st done v []) :
    (∀ y ∈ rest, y ∈ st.heap) ∧ rest.Pairwise (fun a b =>
      a.2 = b.2 → ¬ (k.le a.1 (st.dist a.2) ∧ k.le b.1 (st.dist b.2))) ∧
    ∀ y ∈ rest, x.2 = y.2 → ¬ (k.le x.1 (st.dist x.2) ∧ k.le y.1 (st.dist y.2)) := by
  have pw := (p.pairwise_iff (fun {a b} h e hh => h e.symm hh.symm)).1 I.once
  exact ⟨fun y hy => p.mem_iff.2 (List.mem_cons_of_mem _ hy), (List.pairwise_cons.1 pw).2,
    (List.pairwise_cons.1 pw).1⟩

/-- An entry a lower cost has overtaken is only dropped. -/
theorem Inv.skip {k : Costs C} {adj : Nat → List (Arc C)} {nodes done : List Nat}
    {s t v : Nat} {st : State C} {x : Item C} {rest : List (Item C)}
    (p : st.heap.Perm (x :: rest)) (stale : ¬ k.le x.1 (st.dist x.2))
    (I : Inv k adj nodes s t st done v []) :
    Inv k adj nodes s t { st with heap := rest } done v [] := by
  obtain ⟨sub, once, _⟩ := I.popped p
  refine { I with
    above := fun y hy => I.above y (sub y hy)
    exact_ := fun y hy => I.exact_ y (sub y hy)
    known := fun y hy => I.known y (sub y hy)
    once := once
    live := fun y hy h => ?_
    spent := fun y hy => I.spent y (sub y hy)
    low := fun u hu y hy => I.low u hu y (sub y hy) }
  obtain ⟨c, hc, h⟩ := I.live y hy h
  refine ⟨c, ?_, h⟩
  rcases List.mem_cons.1 (p.mem_iff.1 hc) with rfl | hc
  · exact (stale h).elim
  · exact hc

/-- The first entry's node, reached at no less, is finished. -/
theorem Inv.finish {k : Costs C} {adj : Nat → List (Arc C)} {nodes done : List Nat}
    {s t v : Nat} {st : State C} {x : Item C} {rest : List (Item C)}
    (p : st.heap.Perm (x :: rest)) (first : ∀ y ∈ st.heap, k.le x.1 y.1)
    (fresh : k.le x.1 (st.dist x.2)) (nt : x.2 ≠ t) (I : Inv k adj nodes s t st done v []) :
    x.1 = st.dist x.2 ∧ x.2 ∉ done ∧
    Inv k adj nodes s t { st with heap := rest } (x.2 :: done) x.2 (adj x.2) := by
  obtain ⟨sub, once, others⟩ := I.popped p
  have hx : x ∈ st.heap := p.mem_iff.2 (List.mem_cons_self ..)
  have same := I.exact_ x hx fresh
  have new : x.2 ∉ done := fun h => I.spent x hx h fresh
  refine ⟨same, new, ?_⟩
  exact {
    source := I.source
    above := fun y hy => I.above y (sub y hy)
    exact_ := fun y hy => I.exact_ y (sub y hy)
    known := fun y hy => I.known y (sub y hy)
    once := once
    live := by
      intro y hy h
      obtain ⟨c, hc, h⟩ := I.live y (fun m => hy (List.mem_cons_of_mem _ m)) h
      refine ⟨c, ?_, h⟩
      rcases List.mem_cons.1 (p.mem_iff.1 hc) with rfl | hc
      · exact (hy (List.mem_cons_self ..)).elim
      · exact hc
    spent := by
      intro y hy hd h
      rcases List.mem_cons.1 hd with e | hd
      · exact others y hy e.symm ⟨fresh, h⟩
      · exact I.spent y (sub y hy) hd h
    low := by
      intro u hu y hy
      rcases List.mem_cons.1 hu with rfl | hu
      · show k.le (st.dist x.2) y.1
        rw [← same]; exact first y (sub y hy)
      · exact I.low u hu y (sub y hy)
    edges := by
      intro u hu a ha
      rcases List.mem_cons.1 hu with rfl | hu
      · exact .inl ⟨rfl, ha⟩
      · rcases I.edges u hu a ha with ⟨_, h⟩ | h
        · cases h
        · exact .inr h
    back := fun j p e h =>
      have ⟨hp, r⟩ := I.back j p e h
      ⟨List.mem_cons_of_mem _ hp, r⟩
    unset := I.unset
    nodup := List.nodup_cons.2 ⟨new, I.nodup⟩
    ordered := ⟨fun q e h => (I.back _ q e h).1, I.ordered⟩
    reached := by
      intro u hu
      rcases List.mem_cons.1 hu with rfl | hu
      · exact (I.known x hx).2
      · exact I.reached u hu
    within := by
      intro u hu
      rcases List.mem_cons.1 hu with rfl | hu
      · exact (I.known x hx).1
      · exact I.within u hu
    away := by
      intro h
      rcases List.mem_cons.1 h with e | h
      · exact nt e.symm
      · exact I.away h
    last := by
      intro u hu
      show k.le (st.dist u) (st.dist x.2)
      rw [← same]
      rcases List.mem_cons.1 hu with rfl | hu
      · rw [← same]; exact first x hx
      · exact I.low u hu x hx }

/-- Edges of the nodes not finished yet. -/
def following (adj : Nat → List (Arc C)) (white : List Nat) : Nat :=
  (white.map fun v => (adj v).length).sum

/-- Where the loop stops: nothing is left, or the target is first. -/
def Stopped (k : Costs C) (t : Nat) (heap : List (Item C)) : Prop :=
  heap = [] ∨ ∃ c, (c, t) ∈ heap ∧ ∀ y ∈ heap, k.le c y.1

theorem run_stops {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)} {nodes : List Nat}
    {s t : Nat} (closed : ∀ u ∈ nodes, ∀ a ∈ adj u, a.1 ∈ nodes) :
    ∀ (fuel : Nat) (st : State C) (done white : List Nat) (v : Nat),
      Inv k adj nodes s t st done v [] → (∀ x ∈ nodes, x ∉ done → x ∈ white) →
      st.heap.length + following adj white ≤ fuel →
      ∃ heap done v, Stopped k t heap ∧
        Inv k adj nodes s t { run k adj t fuel st with heap := heap } done v []
  | 0, st, done, white, v, I, _, h => by
    have : st.heap = [] := List.eq_nil_of_length_eq_zero (by omega)
    exact ⟨[], done, v, .inl rfl, by rw [← this]; exact I⟩
  | fuel + 1, st, done, white, v, I, hw, h => by
    rw [run]
    split
    · rename_i e
      exact ⟨[], done, v, .inl rfl, by rw [← e]; exact I⟩
    · rename_i x xs e
      have p : st.heap.Perm ((pick k x xs).1 :: (pick k x xs).2) := e ▸ pick_perm k xs x
      have first : ∀ y ∈ st.heap, k.le (pick k x xs).1.1 y.1 := e ▸ pick_first L xs x
      generalize pick k x xs = r at p first
      have len := p.length_eq
      rw [List.length_cons] at len
      dsimp only
      split
      · rename_i et
        refine ⟨st.heap, done, v, .inr ⟨r.1.1, ?_, first⟩, I⟩
        rw [← et]
        exact p.mem_iff.2 (List.mem_cons_self ..)
      · rename_i nt
        split
        · rename_i stale
          exact run_stops L closed fuel _ done white v (I.skip p (less_iff.1 stale)) hw
            (by simp only; omega)
        · rename_i fresh
          have fresh : k.le r.1.1 (st.dist r.1.2) :=
            Decidable.byContradiction fun n => fresh (less_iff.2 n)
          obtain ⟨same, new, J⟩ := I.finish p first fresh nt
          have hx : r.1.2 ∈ white :=
            hw _ (I.known _ (p.mem_iff.2 (List.mem_cons_self ..))).1 new
          obtain ⟨K, len'⟩ := J.follow L closed (List.mem_cons_self ..) (adj r.1.2) _
            (fun _ h => h)
          rw [same]
          refine run_stops L closed fuel _ (r.1.2 :: done) (white.erase r.1.2) r.1.2 K
            (fun y hy hn => ?_) ?_
          · exact (List.mem_erase_of_ne fun e => hn (by rw [e]; exact List.mem_cons_self ..)).2
              (hw y hy fun m => hn (List.mem_cons_of_mem _ m))
          · have : following adj white = (adj r.1.2).length + following adj (white.erase r.1.2) := by
              unfold following
              rw [((List.perm_cons_erase hx).map _).sum_nat, List.map_cons, List.sum_cons]
            simp only at len'
            omega

/-- A walk from `s`, and what it costs. -/
inductive Walk (k : Costs C) (adj : Nat → List (Arc C)) (s : Nat) : Nat → C → Prop
  | nil : Walk k adj s s k.zero
  | step {x y e : Nat} {w c : C} : Walk k adj s x c → (y, e, w) ∈ adj x →
      Walk k adj s y (k.add c w)

/-- A path from `s` told from its far end: its nodes, its edges and its cost. -/
inductive Route (k : Costs C) (adj : Nat → List (Arc C)) (s : Nat) :
    Nat → List Nat → List Nat → C → Prop
  | nil : Route k adj s s [s] [] k.zero
  | step {x y e : Nat} {w c : C} {ns es : List Nat} : Route k adj s x ns es c →
      (y, e, w) ∈ adj x → Route k adj s y (y :: ns) (e :: es) (k.add c w)

theorem Route.walk {k : Costs C} {adj : Nat → List (Arc C)} {s x : Nat} {ns es : List Nat} {c : C}
    (r : Route k adj s x ns es c) : Walk k adj s x c := by
  induction r with
  | nil => exact .nil
  | step _ h ih => exact .step ih h

/-- Every walk costs at least what the search stopped at, or ends at a finished
node that it reached at no less. -/
theorem Inv.bound {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)} {nodes done : List Nat}
    {s t v : Nat} {st : State C} (I : Inv k adj nodes s t st done v []) {b : C}
    (hb : ∀ y ∈ st.heap, k.le b y.1) {x : Nat} {c : C} (w : Walk k adj s x c) :
    (x ∈ done ∧ k.le (st.dist x) c) ∨ k.le b c := by
  have reach : ∀ y c, k.le (st.dist y) c → (y ∈ done ∧ k.le (st.dist y) c) ∨ k.le b c := by
    intro y c h
    by_cases d : y ∈ done
    · exact .inl ⟨d, h⟩
    · right
      by_cases f : k.less (st.dist y) k.top
      · obtain ⟨c', hc, h'⟩ := I.live y d f
        exact L.trans _ _ _ (hb _ hc) (L.trans _ _ _ h' h)
      · have f : k.le k.top (st.dist y) := Decidable.byContradiction fun n => f (less_iff.2 n)
        exact L.trans _ _ _ (L.most b) (L.trans _ _ _ f h)
  induction w with
  | nil => exact reach s _ (by rw [I.source.1]; exact L.refl _)
  | @step x y e w c _ a ih =>
    rcases ih with ⟨d, h⟩ | h
    · rcases I.edges x d _ a with ⟨_, h'⟩ | h'
      · cases h'
      · exact reach y _ (L.trans _ _ _ h' (L.mono _ _ w h))
    · exact .inr (L.trans _ _ _ h (L.grows c w))

theorem Inv.least {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)} {nodes done : List Nat}
    {s t v : Nat} {st : State C} (I : Inv k adj nodes s t st done v [])
    (h : Stopped k t st.heap) {c : C} (w : Walk k adj s t c) : k.le (st.dist t) c := by
  rcases h with h | ⟨b, hb, first⟩
  · rcases I.bound L (b := k.top) (by simp [h]) w with ⟨_, h⟩ | h
    · exact h
    · exact L.trans _ _ _ (L.most _) h
  · rcases I.bound L first w with ⟨_, h⟩ | h
    · exact h
    · exact L.trans _ _ _ (I.above _ hb) h

/-- The way back from a node is a route to it, over finished nodes, each once. -/
theorem Inv.route {k : Costs C} {adj : Nat → List (Arc C)} {nodes done : List Nat}
    {s t v : Nat} {st : State C} (I : Inv k adj nodes s t st done v []) {ds : List Nat}
    {j fuel : Nat} (nod : ds.Nodup) (ord : Ordered st.prev ds) (sub : ∀ d ∈ ds, d ∈ done)
    (new : j ∉ ds) (hj : j = s ∨ st.prev j ≠ none)
    (from_ : ∀ p e, st.prev j = some (p, e) → p ∈ ds) (hf : ds.length < fuel) :
    Route k adj s j (trace st.prev fuel j).1 (trace st.prev fuel j).2 (st.dist j) ∧
      (∀ x ∈ (trace st.prev fuel j).1, x = j ∨ x ∈ ds) ∧ (trace st.prev fuel j).1.Nodup := by
  have base : ∀ {ds : List Nat} {j fuel : Nat}, (j = s ∨ st.prev j ≠ none) → st.prev j = none →
      Route k adj s j (trace st.prev (fuel + 1) j).1 (trace st.prev (fuel + 1) j).2 (st.dist j) ∧
      (∀ x ∈ (trace st.prev (fuel + 1) j).1, x = j ∨ x ∈ ds) ∧
        (trace st.prev (fuel + 1) j).1.Nodup := by
    intro ds j fuel hj e
    obtain rfl := hj.resolve_right fun n => n e
    simp only [trace, e, I.source.1]
    exact ⟨.nil, by simp, by simp⟩
  induction ds generalizing j fuel with
  | nil =>
    obtain ⟨fuel, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by omega⟩
    cases e : st.prev j with
    | none => exact base hj e
    | some q => cases from_ q.1 q.2 e
  | cons d ds ih =>
    have nod' := List.nodup_cons.1 nod
    by_cases skip : ∀ p e, st.prev j = some (p, e) → p ∈ ds
    · have := ih nod'.2 ord.2 (fun x hx => sub x (List.mem_cons_of_mem _ hx))
        (fun m => new (List.mem_cons_of_mem _ m)) hj skip (fuel := fuel) (by rw [List.length_cons] at hf; omega)
      exact ⟨this.1, fun x hx => (this.2.1 x hx).imp id (List.mem_cons_of_mem _), this.2.2⟩
    · obtain ⟨fuel, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by omega⟩
      cases e : st.prev j with
      | none => exact base hj e
      | some q =>
        obtain ⟨p, e'⟩ := q
        have hp : p = d := by
          rcases List.mem_cons.1 (from_ p e' e) with h | h
          · exact h
          · refine (skip fun p' e'' h' => ?_).elim
            rw [e] at h'
            cases h'
            exact h
        subst hp
        have := ih nod'.2 ord.2 (fun x hx => sub x (List.mem_cons_of_mem _ hx)) nod'.1
          (I.reached p (sub p (List.mem_cons_self ..))) ord.1
          (fuel := fuel) (by rw [List.length_cons] at hf; omega)
        obtain ⟨_, w, arc, cost⟩ := I.back j p e' e
        simp only [trace, e]
        refine ⟨by rw [cost]; exact this.1.step arc, fun x hx => ?_,
          List.nodup_cons.2 ⟨fun m => ?_, this.2.2⟩⟩
        · rcases List.mem_cons.1 hx with h | h
          · exact .inl h
          · right
            rcases this.2.1 x h with rfl | h
            · exact List.mem_cons_self ..
            · exact List.mem_cons_of_mem _ h
        · rcases this.2.1 j m with rfl | h
          · exact new (List.mem_cons_self ..)
          · exact new (List.mem_cons_of_mem _ h)

theorem start_inv {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)} {nodes : List Nat}
    {s t : Nat} (hs : s ∈ nodes) : Inv k adj nodes s t (start k s) [] s [] := by
  constructor
  case live =>
    intro x _ h
    by_cases e : x = s
    · exact ⟨k.zero, by simp [start, e], L.least _⟩
    · simp only [start, e, ite_false, less_iff] at h
      exact (h (L.refl _)).elim
  case unset =>
    intro j _
    by_cases e : j = s
    · exact .inl e
    · right; simp [start, e]
  all_goals simp [start, Ordered, hs, L.refl]

/-- What the search ends in. -/
theorem ends {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)} {nodes : List Nat}
    (closed : ∀ u ∈ nodes, ∀ a ∈ adj u, a.1 ∈ nodes) {s t : Nat} (hs : s ∈ nodes) :
    ∃ heap done v, Stopped k t heap ∧ Inv k adj nodes s t
      { run k adj t (1 + (nodes.map fun v => (adj v).length).sum) (start k s) with heap := heap }
      done v [] :=
  run_stops L closed _ _ [] nodes s (start_inv L hs) (fun _ h _ => h) (by simp [start, following])

/-- A path answered runs from `s` to `t` along edges, costs what is answered, and
repeats no node. -/
theorem the_answer_is_a_path {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)}
    {nodes : List Nat} (closed : ∀ u ∈ nodes, ∀ a ∈ adj u, a.1 ∈ nodes)
    {s t : Nat} {ns es : List Nat} {c : C} (h : shortest k adj nodes s t = some (ns, es, c)) :
    Route k adj s t ns.reverse es.reverse c ∧ ns.Nodup ∧ k.less c k.top := by
  rw [shortest] at h
  split at h
  · rename_i hst
    obtain ⟨heap, done, v, _, I⟩ := ends (t := t) L closed hst.1
    dsimp only at h
    split at h
    · rename_i fin
      cases h
      have len : done.length ≤ nodes.length :=
        List.Nodup.length_le_of_subset I.nodup fun x hx => I.within x hx
      have hj : t = s ∨ (run k adj t (1 + (nodes.map fun v => (adj v).length).sum)
          (start k s)).prev t ≠ none := by
        by_cases e : (run k adj t (1 + (nodes.map fun v => (adj v).length).sum)
            (start k s)).prev t = none
        · left
          refine (I.unset t e).resolve_right fun h => ?_
          have h : (run k adj t (1 + (nodes.map fun v => (adj v).length).sum) (start k s)).dist t =
            k.top := h
          rw [h, less_iff] at fin
          exact fin (L.refl _)
        · exact .inr e
      have := I.route I.nodup I.ordered (fun _ h => h) I.away hj
        (fun p e h => (I.back t p e h).1) (fuel := nodes.length + 1) (by omega)
      simp only [List.reverse_reverse]
      exact ⟨this.1, (List.reverse_perm _).nodup_iff.2 this.2.2, fin⟩
    · cases h
  · cases h

/-- No walk from `s` to `t` costs less than the path answered. -/
theorem no_walk_costs_less {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)}
    {nodes : List Nat} (closed : ∀ u ∈ nodes, ∀ a ∈ adj u, a.1 ∈ nodes)
    {s t : Nat} {ns es : List Nat} {c c' : C} (h : shortest k adj nodes s t = some (ns, es, c))
    (w : Walk k adj s t c') : k.le c c' := by
  rw [shortest] at h
  split at h
  · rename_i hst
    obtain ⟨heap, done, v, stop, I⟩ := ends (t := t) L closed hst.1
    dsimp only at h
    split at h
    · cases h; exact I.least L stop w
    · cases h
  · cases h

/-- No path is answered exactly when every walk costs the top. -/
theorem none_iff_barred {k : Costs C} (L : Laws k) {adj : Nat → List (Arc C)}
    {nodes : List Nat} (closed : ∀ u ∈ nodes, ∀ a ∈ adj u, a.1 ∈ nodes)
    {s t : Nat} (hs : s ∈ nodes) (ht : t ∈ nodes) :
    shortest k adj nodes s t = none ↔ ∀ c, Walk k adj s t c → k.le k.top c := by
  constructor
  · intro h c w
    rw [shortest, ite_eq_left ⟨hs, ht⟩] at h
    obtain ⟨heap, done, v, stop, I⟩ := ends (t := t) L closed hs
    dsimp only at h
    split at h
    · cases h
    · rename_i fin
      have := Decidable.byContradiction fun n => fin (less_iff.2 n)
      exact L.trans _ _ _ this (I.least L stop w)
  · intro no
    cases h : shortest k adj nodes s t with
    | none => rfl
    | some r =>
      obtain ⟨route, _, fin⟩ := the_answer_is_a_path L closed h
      exact (less_iff.1 fin (no _ route.walk)).elim

/-- Whole numbers and infinity, `none`. -/
def whole : Costs (Option Nat) where
  zero := some 0
  top := none
  add
    | some a, some b => some (a + b)
    | _, _ => none
  le
    | _, none => true
    | none, some _ => false
    | some a, some b => decide (a ≤ b)

/-- They keep the laws, so the laws can be kept. -/
theorem whole_laws : Laws whole := by
  constructor
  all_goals simp only [whole]
  · rintro (_ | a) (_ | b) <;> simp; omega
  · rintro (_ | a) (_ | b) (_ | c) <;> simp; omega
  · rintro (_ | a) <;> simp
  · rintro (_ | a) <;> simp
  · rintro (_ | a) (_ | b) <;> simp
  · rintro (_ | a) (_ | b) (_ | c) <;> simp

end Drsg.Shortest
