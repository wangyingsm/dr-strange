/-!
Orders and cycles: `toposort`, `cycle_witness` and `cycles` in
`crates/dr-strange-core/src/compute/algo.rs`.

A graph is its nodes, each once, and for each the targets of its edges, an edge
said twice listed twice. `toposort` places nodes in waves, each the nodes no
unplaced node points at. The claims: what it answers holds every node once
(`every_node_is_placed`), a node's generation is above that of every node
pointing at it and one more than some such node's (`an_edge_climbs`,
`a_generation_is_a_depth`), so no edge points back along the order
(`no_edge_points_back`), and a node it names instead is on a cycle
(`the_named_node_is_on_a_cycle`). So it orders exactly the graphs without one
(`ordered_iff_acyclic`).

`cycles` walks depth first and reports a cycle for each edge that reaches back
into the path it stands on. Each one reported is a cycle that repeats no node
(`each_reported_is_a_cycle`); asked for at least one, it reports none exactly
when there is none (`none_iff_acyclic`), and fewer are the first of more
(`fewer_are_the_first_of_more`). Asked for none it finds none, whatever the graph
holds (`asked_for_none_it_proves_nothing`), so the code refuses that.
-/

namespace Drsg.Cycles

/-- `b` can be reached from `a` by one edge or more. -/
inductive Reach (succ : Nat → List Nat) : Nat → Nat → Prop
  | one {a b : Nat} : b ∈ succ a → Reach succ a b
  | step {a b c : Nat} : b ∈ succ a → Reach succ b c → Reach succ a c

/-- No node reaches itself. -/
def Acyclic (succ : Nat → List Nat) (nodes : List Nat) : Prop := ∀ v ∈ nodes, ¬ Reach succ v v

/-- Edges stay among the nodes, as `Frame::build` drops those that do not. -/
def Closed (succ : Nat → List Nat) (nodes : List Nat) : Prop :=
  ∀ v ∈ nodes, ∀ u ∈ succ v, u ∈ nodes

/-- How many edges from `xs` arrive at `j`. -/
def into (succ : Nat → List Nat) (xs : List Nat) (j : Nat) : Nat := (xs.flatMap succ).count j

theorem into_append (succ : Nat → List Nat) (xs ys : List Nat) (j : Nat) :
    into succ (xs ++ ys) j = into succ xs j + into succ ys j := by
  simp [into, List.flatMap_append, List.count_append]

theorem into_pos {succ : Nat → List Nat} {xs : List Nat} {j : Nat} :
    0 < into succ xs j ↔ ∃ i ∈ xs, j ∈ succ i := by
  simp [into, List.count_pos_iff, List.mem_flatMap]

/-- Some of the nodes, then the rest, are the nodes. -/
theorem split {nodes xs : List Nat} (hn : nodes.Nodup) (hx : xs.Nodup) (sub : ∀ x ∈ xs, x ∈ nodes) :
    nodes.Perm (xs ++ nodes.filter (· ∉ xs)) := by
  refine (List.perm_ext_iff_of_nodup hn ?_).2 fun a => ?_
  · refine List.nodup_append.2 ⟨hx, hn.filter _, fun a ha b hb e => ?_⟩
    subst e
    simp [ha] at hb
  · by_cases h : a ∈ xs <;> simp [h]
    exact sub a h

theorem into_split {succ : Nat → List Nat} {nodes xs : List Nat} (hn : nodes.Nodup)
    (hx : xs.Nodup) (sub : ∀ x ∈ xs, x ∈ nodes) (j : Nat) :
    into succ nodes j = into succ xs j + into succ (nodes.filter (· ∉ xs)) j := by
  rw [← into_append]
  exact ((split hn hx sub).flatMap_right succ).count_eq j

/-- Ascending. -/
def ascending (xs : List Nat) : List Nat := xs.mergeSort (fun a b => decide (a ≤ b))

theorem mem_ascending {xs : List Nat} {a : Nat} : a ∈ ascending xs ↔ a ∈ xs :=
  (List.mergeSort_perm xs _).mem_iff

/-- One wave's edges, in turn: each takes one from its target's count, and a
target left with none joins the next wave. -/
def lower (d : Nat → Nat) (next : List Nat) : List Nat → (Nat → Nat) × List Nat
  | [] => (d, next)
  | j :: ts =>
    let left := d j - 1
    lower (fun x => if x = j then left else d x) (if left = 0 then next ++ [j] else next) ts

theorem lower_count (ts : List Nat) : ∀ (d : Nat → Nat) (next : List Nat) (x : Nat),
    (lower d next ts).1 x = d x - ts.count x := by
  induction ts with
  | nil => simp [lower]
  | cons j ts ih =>
    intro d next x
    rw [lower]; dsimp only
    rw [ih, List.count_cons]
    by_cases h : x = j
    · subst h; simp; omega
    · have : ¬ j = x := fun e => h e.symm
      simp [h, this]

/-- Where no count runs out early, the next wave gains the targets whose last
edge went, each once. -/
theorem lower_next (ts : List Nat) : ∀ (d : Nat → Nat) (next : List Nat),
    (∀ x, ts.count x ≤ d x) →
    (∀ x, x ∈ (lower d next ts).2 ↔ x ∈ next ∨ (0 < d x ∧ ts.count x = d x)) ∧
    (next.Nodup → (∀ x ∈ next, d x = 0) → (lower d next ts).2.Nodup) := by
  induction ts with
  | nil =>
    intro d next _
    refine ⟨fun x => ?_, fun h _ => h⟩
    simp only [lower, List.count_nil]
    constructor
    · exact .inl
    · rintro (h | h)
      · exact h
      · omega
  | cons j ts ih =>
    intro d next hc
    have hj := hc j
    rw [List.count_cons_self] at hj
    have hc' : ∀ x, ts.count x ≤ (if x = j then d j - 1 else d x) := by
      intro x
      have := hc x
      rw [List.count_cons] at this
      split
      · rename_i e; subst e; omega
      · split at this <;> omega
    obtain ⟨m, n⟩ := ih (fun x => if x = j then d j - 1 else d x)
      (if d j - 1 = 0 then next ++ [j] else next) hc'
    rw [lower]; dsimp only
    refine ⟨fun x => ?_, fun hn hz => n ?_ ?_⟩
    · rw [m x, List.count_cons]
      by_cases e : x = j
      · subst e
        by_cases z : d x - 1 = 0
        · have : ts.count x = 0 := by omega
          simp [z, this]; right; omega
        · simp only [z, ite_false, ite_true, beq_self_eq_true]
          constructor <;> rintro (h | h)
          · exact .inl h
          · right; omega
          · exact .inl h
          · right; omega
      · have e' : ¬ j = x := fun h => e h.symm
        by_cases z : d j - 1 = 0 <;> simp [z, e, e']
    · split
      · refine List.nodup_append.2 ⟨hn, by simp, fun a ha b hb e => ?_⟩
        rw [List.mem_singleton] at hb
        have := hz a ha
        rw [e, hb] at this
        omega
      · exact hn
    · intro x hx
      by_cases z : d j - 1 = 0
      · by_cases e : x = j
        · simp [e, z]
        · simp only [z, ite_true, List.mem_append, List.mem_singleton, e, or_false] at hx
          simp [e, hz x hx]
      · simp only [z, ite_false] at hx
        have := hz x hx
        by_cases e : x = j
        · subst e; omega
        · simp [e, this]

/-- The waves: each is placed, one generation up from the last, and its edges
make the next. -/
def peel (succ : Nat → List Nat) :
    Nat → List (Nat × Nat) → List Nat → (Nat → Nat) → Nat → List (Nat × Nat) × (Nat → Nat)
  | 0, order, _, d, _ => (order, d)
  | fuel + 1, order, wave, d, g =>
    if wave = [] then (order, d) else
      let r := lower d [] (wave.flatMap succ)
      peel succ fuel (order ++ wave.map (·, g)) (ascending r.2) r.1 (g + 1)

/-- What holds before each wave. -/
structure Inv (succ : Nat → List Nat) (nodes : List Nat) (order : List (Nat × Nat))
    (wave : List Nat) (d : Nat → Nat) (g : Nat) : Prop where
  nodup : (order.map (·.1) ++ wave).Nodup
  sub : ∀ j ∈ order.map (·.1) ++ wave, j ∈ nodes
  deg : ∀ j, d j + into succ (order.map (·.1)) j = into succ nodes j
  zero : ∀ j ∈ nodes, d j = 0 ↔ j ∈ order.map (·.1) ++ wave
  gens : ∀ p ∈ order, p.2 < g
  edge : ∀ p ∈ order, ∀ q ∈ order, q.1 ∈ succ p.1 → p.2 < q.2
  deep : ∀ q ∈ order, q.2 = 0 ∨ ∃ p ∈ order, q.1 ∈ succ p.1 ∧ p.2 + 1 = q.2
  front : g = 0 ∨ ∀ j ∈ wave, ∃ p ∈ order, j ∈ succ p.1 ∧ p.2 + 1 = g
  along : order.Pairwise fun p q => p.2 ≤ q.2

/-- A node no count is left for is pointed at by placed nodes only. -/
theorem Inv.settled {succ : Nat → List Nat} {nodes wave : List Nat} {order : List (Nat × Nat)}
    {d : Nat → Nat} {g : Nat} (hn : nodes.Nodup) (I : Inv succ nodes order wave d g) {i j : Nat}
    (hi : i ∈ nodes) (hj : d j = 0) (e : j ∈ succ i) : i ∈ order.map (·.1) := by
  apply Decidable.byContradiction
  intro no
  have h1 := into_split (succ := succ) hn (List.nodup_append.1 I.nodup).1
    (fun x hx => I.sub x (List.mem_append_left _ hx)) j
  have h2 := I.deg j
  have h3 : 0 < into succ (nodes.filter (· ∉ order.map (·.1))) j :=
    into_pos.2 ⟨i, List.mem_filter.2 ⟨hi, by simpa using no⟩, e⟩
  omega

theorem Inv.next {succ : Nat → List Nat} {nodes wave : List Nat} {order : List (Nat × Nat)}
    {d : Nat → Nat} {g : Nat} (hn : nodes.Nodup) (hc : Closed succ nodes)
    (I : Inv succ nodes order wave d g) :
    Inv succ nodes (order ++ wave.map (·, g)) (ascending (lower d [] (wave.flatMap succ)).2)
      (lower d [] (wave.flatMap succ)).1 (g + 1) := by
  have names : (order ++ wave.map (·, g)).map (·.1) = order.map (·.1) ++ wave := by
    simp [List.map_map, Function.comp_def]
  have enough : ∀ x, (wave.flatMap succ).count x ≤ d x := by
    intro x
    have h1 := into_split (succ := succ) hn I.nodup I.sub x
    rw [into_append] at h1
    have h2 := I.deg x
    show into succ wave x ≤ d x
    omega
  obtain ⟨mem, nod⟩ := lower_next _ d [] enough
  have nod := nod .nil (by simp)
  have mem : ∀ x, x ∈ ascending (lower d [] (wave.flatMap succ)).2 ↔
      0 < d x ∧ (wave.flatMap succ).count x = d x := by
    intro x; rw [mem_ascending, mem x]; simp
  have source : ∀ x, x ∈ ascending (lower d [] (wave.flatMap succ)).2 →
      ∃ i ∈ wave, x ∈ succ i := by
    intro x hx
    have := (mem x).1 hx
    exact into_pos.1 (show 0 < into succ wave x by unfold into; omega)
  have mine : ∀ i ∈ wave, i ∈ nodes := fun i h => I.sub i (List.mem_append_right _ h)
  have within : ∀ x, x ∈ ascending (lower d [] (wave.flatMap succ)).2 → x ∈ nodes := by
    intro x hx
    obtain ⟨i, hi, e⟩ := source x hx
    exact hc i (mine i hi) x e
  constructor
  · rw [names]
    refine List.nodup_append.2 ⟨I.nodup, (List.mergeSort_perm _ _).nodup_iff.2 nod, ?_⟩
    intro a ha b hb e
    subst e
    have := (I.zero a (I.sub a ha)).2 ha
    have := ((mem a).1 hb).1
    omega
  · rw [names]
    intro j hj
    rcases List.mem_append.1 hj with h | h
    · exact I.sub j h
    · exact within j h
  · intro j
    rw [names, lower_count, into_append]
    have h1 := enough j
    have h2 := I.deg j
    unfold into at *
    omega
  · intro j hj
    rw [names, lower_count, List.mem_append, ← I.zero j hj, mem j]
    have := enough j
    omega
  · intro p hp
    rcases List.mem_append.1 hp with h | h
    · have := I.gens p h; omega
    · obtain ⟨i, _, rfl⟩ := List.mem_map.1 h; simp
  · intro p hp q hq e
    have hq0 : d q.1 = 0 := by
      have : q.1 ∈ order.map (·.1) ++ wave := names ▸ List.mem_map_of_mem hq
      exact (I.zero _ (I.sub _ this)).2 this
    have hp' : p.1 ∈ order.map (·.1) ++ wave := names ▸ List.mem_map_of_mem hp
    have placed := I.settled hn (I.sub _ hp') hq0 e
    rcases List.mem_append.1 hp with h | h
    · rcases List.mem_append.1 hq with h' | h'
      · exact I.edge p h q h' e
      · obtain ⟨j, _, rfl⟩ := List.mem_map.1 h'
        exact I.gens p h
    · obtain ⟨i, hi, rfl⟩ := List.mem_map.1 h
      exact ((List.nodup_append.1 I.nodup).2.2 i placed i hi rfl).elim
  · intro q hq
    rcases List.mem_append.1 hq with h | h
    · rcases I.deep q h with h | ⟨p, hp, h⟩
      · exact .inl h
      · exact .inr ⟨p, List.mem_append_left _ hp, h⟩
    · obtain ⟨j, hj, rfl⟩ := List.mem_map.1 h
      rcases I.front with h | h
      · exact .inl h
      · obtain ⟨p, hp, h⟩ := h j hj
        exact .inr ⟨p, List.mem_append_left _ hp, h⟩
  · right
    intro j hj
    obtain ⟨i, hi, e⟩ := source j hj
    exact ⟨(i, g), List.mem_append_right _ (List.mem_map_of_mem hi), e, rfl⟩
  · refine List.pairwise_append.2 ⟨I.along, ?_, ?_⟩
    · rw [List.pairwise_map]
      exact List.pairwise_of_forall (fun _ _ => Nat.le_refl g)
    · intro p hp q hq
      obtain ⟨j, _, rfl⟩ := List.mem_map.1 hq
      exact Nat.le_of_lt (I.gens p hp)

/-- One wave for each node is waves enough. -/
theorem peel_ends {succ : Nat → List Nat} {nodes : List Nat} (hn : nodes.Nodup)
    (hc : Closed succ nodes) : ∀ (fuel : Nat) (order : List (Nat × Nat)) (wave : List Nat)
    (d : Nat → Nat) (g : Nat), Inv succ nodes order wave d g → nodes.length ≤ order.length + fuel →
    ∃ g', Inv succ nodes (peel succ fuel order wave d g).1 [] (peel succ fuel order wave d g).2 g'
  | 0, order, wave, d, g, I, h => by
    have := (split hn I.nodup I.sub).length_eq
    simp only [List.length_append, List.length_map] at this
    have : wave = [] := List.eq_nil_of_length_eq_zero (by omega)
    subst this
    exact ⟨g, I⟩
  | fuel + 1, order, wave, d, g, I, h => by
    rw [peel]
    split
    · rename_i e; subst e; exact ⟨g, I⟩
    · rename_i e
      have := List.length_pos_iff.2 e
      exact peel_ends hn hc fuel _ _ _ _ (I.next hn hc) (by
        rw [List.length_append, List.length_map]; omega)

/-- The unplaced nodes pointing at `v`. -/
def before (succ : Nat → List Nat) (unplaced : List Nat) (v : Nat) : List Nat :=
  unplaced.filter fun i => decide (v ∈ succ i)

/-- `cycle_witness`: back along the smallest unplaced predecessor until a node
is met again. -/
def walk (succ : Nat → List Nat) (unplaced : List Nat) : Nat → List Nat → Nat → Nat
  | 0, _, cur => cur
  | fuel + 1, seen, cur =>
    if cur ∈ seen then cur
    else walk succ unplaced fuel (cur :: seen) ((before succ unplaced cur).min?.getD cur)

theorem walk_finds {succ : Nat → List Nat} {unplaced : List Nat} (hu : unplaced.Nodup)
    (back : ∀ v ∈ unplaced, ∃ i ∈ unplaced, v ∈ succ i) : ∀ (fuel : Nat) (seen : List Nat)
    (cur : Nat), seen.Nodup → (∀ s ∈ seen, s ∈ unplaced ∧ Reach succ cur s) → cur ∈ unplaced →
    unplaced.length < seen.length + fuel →
    walk succ unplaced fuel seen cur ∈ unplaced ∧
      Reach succ (walk succ unplaced fuel seen cur) (walk succ unplaced fuel seen cur)
  | 0, seen, cur, hs, hr, _, h => by
    have := (split hu hs fun x hx => (hr x hx).1).length_eq
    rw [List.length_append] at this
    omega
  | fuel + 1, seen, cur, hs, hr, hcur, h => by
    rw [walk]
    split
    · rename_i m; exact ⟨hcur, (hr cur m).2⟩
    · rename_i m
      obtain ⟨i, hi, e⟩ := back cur hcur
      have some : i ∈ before succ unplaced cur := List.mem_filter.2 ⟨hi, by simpa using e⟩
      cases hm : (before succ unplaced cur).min? with
      | none => rw [List.min?_eq_none_iff] at hm; rw [hm] at some; cases some
      | some p =>
        have hp := List.mem_filter.1 (List.min?_mem hm)
        have e : cur ∈ succ p := by simpa using hp.2
        rw [Option.getD_some]
        refine walk_finds hu back fuel (cur :: seen) p (List.nodup_cons.2 ⟨m, hs⟩) ?_ hp.1 (by
          rw [List.length_cons]; omega)
        intro s h
        rcases List.mem_cons.1 h with rfl | h
        · exact ⟨hcur, .one e⟩
        · exact ⟨(hr s h).1, .step e (hr s h).2⟩

/-- An order, each node with its generation, or a node on a cycle. -/
inductive Answer
  | sorted (order : List (Nat × Nat))
  | cyclic (node : Nat)

/-- What the waves leave: the nodes they placed, and the counts. -/
def placed (succ : Nat → List Nat) (nodes : List Nat) : List (Nat × Nat) × (Nat → Nat) :=
  let d := into succ nodes
  peel succ nodes.length [] (ascending (nodes.filter (d · = 0))) d 0

/-- `toposort` of the nodes, in the order the edges in `succ` point. -/
def toposort (succ : Nat → List Nat) (nodes : List Nat) : Answer :=
  let r := placed succ nodes
  if r.1.length = nodes.length then .sorted r.1 else
    let unplaced := nodes.filter (0 < r.2 ·)
    .cyclic (walk succ unplaced (nodes.length + 1) [] (unplaced.min?.getD 0))

theorem placed_inv {succ : Nat → List Nat} {nodes : List Nat} (hn : nodes.Nodup)
    (hc : Closed succ nodes) :
    ∃ g, Inv succ nodes (placed succ nodes).1 [] (placed succ nodes).2 g := by
  refine peel_ends hn hc _ _ _ _ _ ?_ (by simp)
  have all : ∀ j, j ∈ ascending (nodes.filter (into succ nodes · = 0)) ↔
      j ∈ nodes ∧ into succ nodes j = 0 := by
    intro j; rw [mem_ascending, List.mem_filter]; simp
  constructor
  · rw [List.map_nil, List.nil_append]
    exact (List.mergeSort_perm _ _).nodup_iff.2 (hn.filter _)
  · intro j hj
    exact ((all j).1 (by simpa using hj)).1
  · intro j; simp [into]
  · intro j hj
    simp only [List.map_nil, List.nil_append, all j, hj, true_and]
  · simp
  · simp
  · simp
  · exact .inl rfl
  · exact .nil

theorem sorted_inv {succ : Nat → List Nat} {nodes : List Nat} {order : List (Nat × Nat)}
    (hn : nodes.Nodup) (hc : Closed succ nodes) (h : toposort succ nodes = .sorted order) :
    order.length = nodes.length ∧ ∃ d g, Inv succ nodes order [] d g := by
  rw [toposort] at h; dsimp only at h
  split at h
  · rename_i l
    cases h
    obtain ⟨g, I⟩ := placed_inv hn hc
    exact ⟨l, _, g, I⟩
  · cases h

/-- An order holds every node, once. -/
theorem every_node_is_placed {succ : Nat → List Nat} {nodes : List Nat} {order : List (Nat × Nat)}
    (hn : nodes.Nodup) (hc : Closed succ nodes) (h : toposort succ nodes = .sorted order) :
    (order.map (·.1)).Perm nodes := by
  obtain ⟨l, d, g, I⟩ := sorted_inv hn hc h
  have nod : (order.map (·.1)).Nodup := by simpa using I.nodup
  have p := split hn nod fun x hx => I.sub x (by simpa using hx)
  have := p.length_eq
  simp only [List.length_append, List.length_map] at this
  rw [List.eq_nil_of_length_eq_zero (by omega : (nodes.filter (· ∉ order.map (·.1))).length = 0),
    List.append_nil] at p
  exact p.symm

/-- A node's generation is above that of every node pointing at it. -/
theorem an_edge_climbs {succ : Nat → List Nat} {nodes : List Nat} {order : List (Nat × Nat)}
    (hn : nodes.Nodup) (hc : Closed succ nodes) (h : toposort succ nodes = .sorted order)
    {i j gi gj : Nat} (hi : (i, gi) ∈ order) (hj : (j, gj) ∈ order) (e : j ∈ succ i) : gi < gj := by
  obtain ⟨_, d, g, I⟩ := sorted_inv hn hc h
  exact I.edge _ hi _ hj e

/-- And one more than some such node's, unless it is 0. -/
theorem a_generation_is_a_depth {succ : Nat → List Nat} {nodes : List Nat}
    {order : List (Nat × Nat)} (hn : nodes.Nodup) (hc : Closed succ nodes)
    (h : toposort succ nodes = .sorted order) {j gj : Nat} (hj : (j, gj) ∈ order) :
    gj = 0 ∨ ∃ i gi, (i, gi) ∈ order ∧ j ∈ succ i ∧ gi + 1 = gj := by
  obtain ⟨_, d, g, I⟩ := sorted_inv hn hc h
  rcases I.deep _ hj with h | ⟨p, hp, h⟩
  · exact .inl h
  · exact .inr ⟨p.1, p.2, hp, h⟩

/-- No node of the order points at itself or at one before it. -/
theorem no_edge_points_back {succ : Nat → List Nat} {nodes : List Nat} {order : List (Nat × Nat)}
    (hn : nodes.Nodup) (hc : Closed succ nodes) (h : toposort succ nodes = .sorted order) :
    (∀ p ∈ order, p.1 ∉ succ p.1) ∧ order.Pairwise fun p q => p.1 ∉ succ q.1 := by
  obtain ⟨_, d, g, I⟩ := sorted_inv hn hc h
  refine ⟨fun p hp e => Nat.lt_irrefl _ (I.edge p hp p hp e), ?_⟩
  refine I.along.imp_of_mem fun {p q} hp hq le e => ?_
  have := I.edge q hq p hp e
  omega

/-- A node named in place of an order is on a cycle. -/
theorem the_named_node_is_on_a_cycle {succ : Nat → List Nat} {nodes : List Nat} {v : Nat}
    (hn : nodes.Nodup) (hc : Closed succ nodes) (h : toposort succ nodes = .cyclic v) :
    v ∈ nodes ∧ Reach succ v v := by
  rw [toposort] at h; dsimp only at h
  split at h
  · cases h
  · rename_i short
    obtain ⟨g, I⟩ := placed_inv hn hc
    generalize placed succ nodes = r at *
    have nod : (r.1.map (·.1)).Nodup := by simpa using I.nodup
    have sub : ∀ x ∈ r.1.map (·.1), x ∈ nodes := fun x hx => I.sub x (by simpa using hx)
    have p := split hn nod sub
    have same : nodes.filter (· ∉ r.1.map (·.1)) = nodes.filter (0 < r.2 ·) := by
      refine List.filter_congr fun x hx => ?_
      have := I.zero x hx
      rw [List.append_nil] at this
      by_cases m : x ∈ r.1.map (·.1)
      · simp [m, this.2 m]
      · have : 0 < r.2 x := Nat.pos_of_ne_zero fun z => m (this.1 z)
        simp [m, this]
    have back : ∀ v ∈ nodes.filter (0 < r.2 ·), ∃ i ∈ nodes.filter (0 < r.2 ·), v ∈ succ i := by
      intro v hv
      have pos : 0 < r.2 v := by simpa using (List.mem_filter.1 hv).2
      have h1 := into_split (succ := succ) hn nod sub v
      have h2 := I.deg v
      rw [same] at h1
      exact into_pos.1 (by omega)
    have len := p.length_eq
    rw [same, List.length_append, List.length_map] at len
    injection h with h
    cases hm : (nodes.filter (0 < r.2 ·)).min? with
    | none =>
      rw [List.min?_eq_none_iff] at hm
      rw [hm] at len
      simp only [List.length_nil] at len
      omega
    | some m =>
      rw [hm, Option.getD_some] at h
      have := walk_finds (hn.filter _) back (nodes.length + 1) [] m .nil (by simp)
        (List.min?_mem hm) (by simp only [List.length_nil]; omega)
      rw [h] at this
      exact ⟨(List.mem_filter.1 this.1).1, this.2⟩

/-- A climb along every edge is a climb along every path. -/
theorem reach_climbs {succ : Nat → List Nat} {nodes : List Nat} {order : List (Nat × Nat)}
    (hn : nodes.Nodup) (hc : Closed succ nodes) (h : toposort succ nodes = .sorted order)
    {a b : Nat} (r : Reach succ a b) : ∀ {ga gb}, (a, ga) ∈ order → (b, gb) ∈ order → ga < gb := by
  have mem := fun x => (every_node_is_placed hn hc h).mem_iff (a := x)
  induction r with
  | one e => exact fun ha hb => an_edge_climbs hn hc h ha hb e
  | @step a b c e _ ih =>
    intro ga gc ha hc'
    obtain ⟨p, hp, e'⟩ := List.mem_map.1
      ((mem _).2 (hc _ ((mem _).1 (List.mem_map_of_mem ha)) _ e))
    have hb : (b, p.2) ∈ order := by rw [← e']; exact hp
    have := an_edge_climbs hn hc h ha hb e
    have := ih hb hc'
    omega

/-- There is an order exactly when there is no cycle. -/
theorem ordered_iff_acyclic {succ : Nat → List Nat} {nodes : List Nat} (hn : nodes.Nodup)
    (hc : Closed succ nodes) : (∃ order, toposort succ nodes = .sorted order) ↔ Acyclic succ nodes := by
  constructor
  · rintro ⟨order, h⟩ v hv r
    obtain ⟨p, hp, e⟩ := List.mem_map.1 ((every_node_is_placed hn hc h).mem_iff.2 hv)
    have hb : (v, p.2) ∈ order := by rw [← e]; exact hp
    exact Nat.lt_irrefl _ (reach_climbs hn hc h r hb hb)
  · intro no
    cases h : toposort succ nodes with
    | sorted order => exact ⟨order, rfl⟩
    | cyclic v =>
      obtain ⟨hv, r⟩ := the_named_node_is_on_a_cycle hn hc h
      exact (no v hv r).elim

/-- The nodes the walk stands on, the one it started from first. -/
def path (stack : List (Nat × List Nat)) : List Nat := (stack.map (·.1)).reverse

/-- The part of the path an edge back to `u` closes, `u` again last. -/
def closing (stack : List (Nat × List Nat)) (u : Nat) : List Nat :=
  (path stack).dropWhile (· != u) ++ [u]

/-- What the walk has left to do: an edge or a node each step uses up. -/
def work (succ : Nat → List Nat) (roots white : List Nat) (stack : List (Nat × List Nat)) : Nat :=
  roots.length + (white.map fun v => (succ v).length + 1).sum +
    (stack.map fun e => e.2.length + 1).sum

theorem work_erase (succ : Nat → List Nat) {white : List Nat} {u : Nat} (h : u ∈ white) :
    (white.map fun v => (succ v).length + 1).sum =
      (succ u).length + 1 + ((white.erase u).map fun v => (succ v).length + 1).sum := by
  rw [((List.perm_cons_erase h).map _).sum_nat, List.map_cons, List.sum_cons]

/-- The walk of `cycles`: `white` are the nodes not yet reached, and the stack
holds each node of the path with its edges still to follow, the last on top. It
stops at the `limit`th cycle. -/
def search (succ : Nat → List Nat) (limit : Nat) (roots white : List Nat)
    (stack : List (Nat × List Nat)) (found : List (List Nat)) : List (List Nat) :=
  match stack, roots with
  | [], [] => found
  | [], r :: roots =>
    if _h : r ∈ white then search succ limit roots (white.erase r) [(r, succ r)] found
    else search succ limit roots white [] found
  | (_, []) :: rest, roots => search succ limit roots white rest found
  | (v, u :: us) :: rest, roots =>
    if u ∈ path ((v, u :: us) :: rest) then
      let found := found ++ [closing ((v, u :: us) :: rest) u]
      if limit ≤ found.length then found else search succ limit roots white ((v, us) :: rest) found
    else if _h : u ∈ white then
      search succ limit roots (white.erase u) ((u, succ u) :: (v, us) :: rest) found
    else search succ limit roots white ((v, us) :: rest) found
termination_by work succ roots white stack
decreasing_by
  all_goals simp only [work, List.map_cons, List.sum_cons, List.map_nil, List.sum_nil,
    List.length_cons, List.length_nil]
  all_goals try have := work_erase succ ‹_ ∈ white›
  all_goals omega

/-- `cycles`, stopping at `limit`. -/
def cycles (succ : Nat → List Nat) (limit : Nat) (nodes : List Nat) : List (List Nat) :=
  if limit = 0 then [] else search succ limit nodes nodes [] []

/-- The walk to its end, whatever it finds. -/
def every (succ : Nat → List Nat) (roots white : List Nat) (stack : List (Nat × List Nat)) :
    List (List Nat) :=
  match stack, roots with
  | [], [] => []
  | [], r :: roots =>
    if _h : r ∈ white then every succ roots (white.erase r) [(r, succ r)]
    else every succ roots white []
  | (_, []) :: rest, roots => every succ roots white rest
  | (v, u :: us) :: rest, roots =>
    if u ∈ path ((v, u :: us) :: rest) then
      closing ((v, u :: us) :: rest) u :: every succ roots white ((v, us) :: rest)
    else if _h : u ∈ white then every succ roots (white.erase u) ((u, succ u) :: (v, us) :: rest)
    else every succ roots white ((v, us) :: rest)
termination_by work succ roots white stack
decreasing_by
  all_goals simp only [work, List.map_cons, List.sum_cons, List.map_nil, List.sum_nil,
    List.length_cons, List.length_nil]
  all_goals try have := work_erase succ ‹_ ∈ white›
  all_goals omega

/-- Stopping early only cuts. -/
theorem search_cuts (succ : Nat → List Nat) (limit : Nat) (roots white : List Nat)
    (stack : List (Nat × List Nat)) (found : List (List Nat)) (h : found.length < limit) :
    search succ limit roots white stack found =
      found ++ (every succ roots white stack).take (limit - found.length) := by
  fun_induction search succ limit roots white stack found with
  | case1 white found => simp [every]
  | case2 white found r roots m ih => rw [ih h, every, dite_eq_left m]
  | case3 white found r roots m ih => rw [ih h, every, dite_eq_right m]
  | case4 white found v rest roots ih => rw [ih h]; conv => rhs; rw [every]
  | case5 white found v u us rest roots m found' full =>
    rw [every, ite_eq_left m]
    have : limit - found.length = 1 := by simp [found'] at full; omega
    simp [this, found']
  | case6 white found v u us rest roots m found' more ih =>
    rw [ih (by omega)]
    conv => rhs; rw [every, ite_eq_left m]
    have : limit - found.length = limit - found'.length + 1 := by simp [found'] at more ⊢; omega
    rw [this, List.take_succ_cons]
    simp [found']
  | case7 white found v u us rest roots m w ih => rw [ih h]; conv => rhs; rw [every, ite_eq_right m, dite_eq_left w]
  | case8 white found v u us rest roots m w ih => rw [ih h]; conv => rhs; rw [every, ite_eq_right m, dite_eq_right w]

theorem cycles_cut (succ : Nat → List Nat) (limit : Nat) (nodes : List Nat) :
    cycles succ limit nodes = (every succ nodes nodes []).take limit := by
  unfold cycles
  split
  · rename_i h; simp [h]
  · rw [search_cuts _ _ _ _ _ _ (by simp only [List.length_nil]; omega)]; simp

/-- Asked for fewer, the answer is the first of the answer to more. -/
theorem fewer_are_the_first_of_more (succ : Nat → List Nat) (nodes : List Nat) {j k : Nat}
    (h : j ≤ k) : cycles succ j nodes = (cycles succ k nodes).take j := by
  rw [cycles_cut, cycles_cut, List.take_take, Nat.min_eq_left h]

/-- Each node of a list has an edge to the next. -/
def Chain (succ : Nat → List Nat) : List Nat → Prop
  | a :: b :: l => b ∈ succ a ∧ Chain succ (b :: l)
  | _ => True

theorem Chain.tail {succ : Nat → List Nat} {a : Nat} {l : List Nat} (h : Chain succ (a :: l)) :
    Chain succ l := by
  cases l with
  | nil => trivial
  | cons b l => exact h.2

theorem Chain.snoc {succ : Nat → List Nat} {v u : Nat} (e : u ∈ succ v) : ∀ {l : List Nat},
    Chain succ (l ++ [v]) → Chain succ (l ++ [v] ++ [u])
  | [], _ => ⟨e, trivial⟩
  | [_], h => ⟨h.1, e, trivial⟩
  | _ :: b :: l, h => ⟨h.1, Chain.snoc e (l := b :: l) h.2⟩

theorem Chain.dropWhile {succ : Nat → List Nat} (p : Nat → Bool) : ∀ {l r : List Nat},
    Chain succ (l ++ r) → Chain succ (l.dropWhile p ++ r)
  | [], _, h => h
  | a :: l, r, h => by
    rw [List.dropWhile_cons]
    split
    · exact Chain.dropWhile p (Chain.tail h)
    · exact h

/-- A cycle as it is written: its nodes, each once and with an edge to the
next, and the first again. -/
def IsCycle (succ : Nat → List Nat) (c : List Nat) : Prop :=
  ∃ v p, c = v :: p ++ [v] ∧ (v :: p).Nodup ∧ Chain succ c

theorem Chain.reach {succ : Nat → List Nat} : ∀ {p : List Nat} {a b : Nat},
    Chain succ (a :: p ++ [b]) → Reach succ a b
  | [], _, _, h => .one h.1
  | _ :: _, _, _, h => .step h.1 (Chain.reach h.2)

/-- What holds of the path at each step. -/
structure Walk (succ : Nat → List Nat) (nodes white : List Nat) (stack : List (Nat × List Nat)) :
    Prop where
  chain : Chain succ (path stack)
  nodup : (path stack).Nodup
  fresh : white.Nodup
  apart : ∀ u ∈ white, u ∉ path stack
  edges : ∀ e ∈ stack, ∀ u ∈ e.2, u ∈ succ e.1
  inside : ∀ u, u ∈ white ∨ u ∈ path stack → u ∈ nodes

theorem path_cons (v : Nat) (us : List Nat) (rest : List (Nat × List Nat)) :
    path ((v, us) :: rest) = path rest ++ [v] := by simp [path]

theorem Walk.follow {succ : Nat → List Nat} {nodes white us : List Nat} {v u : Nat}
    {rest : List (Nat × List Nat)} (W : Walk succ nodes white ((v, u :: us) :: rest)) :
    Walk succ nodes white ((v, us) :: rest) where
  chain := by have := W.chain; rw [path_cons] at this ⊢; exact this
  nodup := by have := W.nodup; rw [path_cons] at this ⊢; exact this
  fresh := W.fresh
  apart := by have := W.apart; rw [path_cons] at this ⊢; exact this
  edges := by
    intro e he w hw
    rcases List.mem_cons.1 he with rfl | he
    · exact W.edges _ (List.mem_cons_self ..) w (List.mem_cons_of_mem _ hw)
    · exact W.edges e (List.mem_cons_of_mem _ he) w hw
  inside := by have := W.inside; rw [path_cons] at this ⊢; exact this

theorem Walk.push {succ : Nat → List Nat} {nodes white us : List Nat} {v u : Nat}
    {rest : List (Nat × List Nat)} (W : Walk succ nodes white ((v, u :: us) :: rest)) (h : u ∈ white) :
    Walk succ nodes (white.erase u) ((u, succ u) :: (v, us) :: rest) where
  chain := by
    have := W.chain
    rw [path_cons] at this
    rw [path_cons, path_cons]
    exact this.snoc (W.edges _ (List.mem_cons_self ..) u (List.mem_cons_self ..))
  nodup := by
    rw [path_cons]
    refine List.nodup_append.2 ⟨W.follow.nodup, by simp, fun a ha b hb e => ?_⟩
    rw [List.mem_singleton] at hb
    subst hb e
    exact W.follow.apart _ h ha
  fresh := W.fresh.erase u
  apart := by
    intro w hw m
    rw [path_cons, List.mem_append, List.mem_singleton] at m
    rcases m with m | rfl
    · exact W.follow.apart w (List.mem_of_mem_erase hw) m
    · exact (List.Nodup.not_mem_erase W.fresh) hw
  edges := by
    intro e he w hw
    rcases List.mem_cons.1 he with rfl | he
    · exact hw
    · exact W.follow.edges e he w hw
  inside := by
    intro w hw
    rcases hw with hw | hw
    · exact W.inside w (.inl (List.mem_of_mem_erase hw))
    · rw [path_cons, List.mem_append, List.mem_singleton] at hw
      rcases hw with hw | rfl
      · exact W.follow.inside w (.inr hw)
      · exact W.inside w (.inl h)

theorem Walk.pop {succ : Nat → List Nat} {nodes white : List Nat} {v : Nat}
    {rest : List (Nat × List Nat)} (W : Walk succ nodes white ((v, []) :: rest)) :
    Walk succ nodes white rest where
  chain := by
    have h := W.chain
    rw [path_cons] at h
    revert h
    generalize path rest = l
    induction l with
    | nil => intro _; trivial
    | cons a l ih =>
      intro h
      cases l with
      | nil => trivial
      | cons b l => exact ⟨h.1, ih h.2⟩
  nodup := by have := W.nodup; rw [path_cons] at this; exact (List.nodup_append.1 this).1
  fresh := W.fresh
  apart := by
    intro u hu m
    exact W.apart u hu (by rw [path_cons]; exact List.mem_append_left _ m)
  edges := fun e he => W.edges e (List.mem_cons_of_mem _ he)
  inside := fun u hu => W.inside u (hu.imp id fun m => by
    rw [path_cons]; exact List.mem_append_left _ m)

theorem Walk.root {succ : Nat → List Nat} {nodes white : List Nat} {r : Nat} (W : Walk succ nodes white [])
    (h : r ∈ white) : Walk succ nodes (white.erase r) [(r, succ r)] where
  chain := trivial
  nodup := by simp [path]
  fresh := W.fresh.erase r
  apart := by
    intro w hw m
    simp only [path, List.map_cons, List.map_nil, List.reverse_cons, List.reverse_nil,
      List.nil_append, List.mem_singleton] at m
    subst m
    exact (List.Nodup.not_mem_erase W.fresh) hw
  edges := by
    intro e he w hw
    rw [List.mem_singleton] at he
    subst he
    exact hw
  inside := by
    intro w hw
    rcases hw with hw | hw
    · exact W.inside w (.inl (List.mem_of_mem_erase hw))
    · simp only [path, List.map_cons, List.map_nil, List.reverse_cons, List.reverse_nil,
        List.nil_append, List.mem_singleton] at hw
      subst hw
      exact W.inside w (.inl h)

theorem Walk.closes {succ : Nat → List Nat} {nodes white us : List Nat} {v u : Nat}
    {rest : List (Nat × List Nat)} (W : Walk succ nodes white ((v, u :: us) :: rest))
    (h : u ∈ path ((v, u :: us) :: rest)) : IsCycle succ (closing ((v, u :: us) :: rest) u) := by
  have chain : Chain succ (closing ((v, u :: us) :: rest) u) := by
    refine Chain.dropWhile _ ?_
    have := W.chain
    rw [path_cons] at *
    exact this.snoc (W.edges _ (List.mem_cons_self ..) u (List.mem_cons_self ..))
  have nod := W.nodup.sublist (List.dropWhile_sublist (· != u))
  have start : ∃ p, (path ((v, u :: us) :: rest)).dropWhile (· != u) = u :: p := by
    revert h
    generalize path ((v, u :: us) :: rest) = l
    intro h
    induction l with
    | nil => cases h
    | cons a l ih =>
      rw [List.dropWhile_cons]
      by_cases e : a = u
      · subst e; exact ⟨l, by simp⟩
      · rcases List.mem_cons.1 h with h | h
        · exact (e h.symm).elim
        · simpa [e] using ih h
  obtain ⟨p, e⟩ := start
  rw [e] at nod
  exact ⟨u, p, by rw [closing, e], nod, chain⟩

theorem every_is_a_cycle (succ : Nat → List Nat) (nodes roots white : List Nat)
    (stack : List (Nat × List Nat)) (W : Walk succ nodes white stack) :
    ∀ c ∈ every succ roots white stack, IsCycle succ c ∧ ∀ v ∈ c, v ∈ nodes := by
  fun_induction every succ roots white stack with
  | case1 => simp
  | case2 white r roots m ih => exact ih (W.root m)
  | case3 white r roots m ih => exact ih W
  | case4 white v rest roots ih => exact ih W.pop
  | case5 white v u us rest roots m ih =>
    intro c hc
    rcases List.mem_cons.1 hc with rfl | hc
    · refine ⟨W.closes m, fun w hw => ?_⟩
      rcases List.mem_append.1 hw with hw | hw
      · exact W.inside w (.inr (List.dropWhile_subset _ hw))
      · rw [List.mem_singleton.1 hw]; exact W.inside u (.inr m)
    · exact ih W.follow c hc
  | case6 white v u us rest roots m w ih => exact ih (W.push w)
  | case7 white v u us rest roots m w ih => exact ih W.follow

/-- Each cycle reported is one among the nodes, and repeats none. -/
theorem each_reported_is_a_cycle {succ : Nat → List Nat} {nodes : List Nat} (hn : nodes.Nodup)
    {limit : Nat} {c : List Nat} (h : c ∈ cycles succ limit nodes) :
    IsCycle succ c ∧ ∀ v ∈ c, v ∈ nodes := by
  rw [cycles_cut] at h
  exact every_is_a_cycle succ nodes nodes nodes []
    ⟨trivial, .nil, hn, by simp [path], by simp, by simp [path]⟩ c
    (List.mem_of_mem_take h)

/-- Finished nodes, the last finished first: each points only at ones finished
before it. -/
def Settled (succ : Nat → List Nat) : List Nat → Prop
  | [] => True
  | b :: bs => (∀ u ∈ succ b, u ∈ bs) ∧ Settled succ bs

theorem Settled.reach {succ : Nat → List Nat} {a b : Nat} (r : Reach succ a b) :
    ∀ {bs}, Settled succ bs → a ∈ bs → b ∈ bs := by
  have edge : ∀ {bs a b}, Settled succ bs → a ∈ bs → b ∈ succ a → b ∈ bs := by
    intro bs
    induction bs with
    | nil => intro a b _ h; cases h
    | cons x bs ih =>
      intro a b s h e
      rcases List.mem_cons.1 h with rfl | h
      · exact List.mem_cons_of_mem _ (s.1 b e)
      · exact List.mem_cons_of_mem _ (ih s.2 h e)
  induction r with
  | one e => exact fun s h => edge s h e
  | step e _ ih => exact fun s h => ih s (edge s h e)

theorem Settled.acyclic {succ : Nat → List Nat} : ∀ {bs : List Nat}, Settled succ bs →
    ∀ v ∈ bs, ¬ Reach succ v v
  | [], _, _, h, _ => by cases h
  | b :: bs, s, v, h, r => by
    have inner : v ∈ bs := by
      rcases List.mem_cons.1 h with rfl | h
      · cases r with
        | one e => exact s.1 _ e
        | step e r => exact Settled.reach r s.2 (s.1 _ e)
      · exact h
    exact Settled.acyclic s.2 v inner r

/-- Every edge of a path node is still to be followed, or arrives at a finished
node or at the next of the path. -/
def Owed (succ : Nat → List Nat) (black : List Nat) : Option Nat → List (Nat × List Nat) → Prop
  | _, [] => True
  | above, (v, us) :: rest =>
    (∀ u ∈ succ v, u ∈ us ∨ u ∈ black ∨ above = some u) ∧ Owed succ black (some v) rest

theorem Owed.finish {succ : Nat → List Nat} {black : List Nat} {v : Nat} :
    ∀ {stack above}, Owed succ black above stack → (∀ w, above = some w → w = v) →
      Owed succ (v :: black) none stack
  | [], _, _, _ => trivial
  | (x, us) :: rest, above, h, ha => by
    refine ⟨fun u hu => ?_, ?_⟩
    · rcases h.1 u hu with h | h | h
      · exact .inl h
      · exact .inr (.inl (List.mem_cons_of_mem _ h))
      · exact .inr (.inl (by rw [ha u h]; exact List.mem_cons_self ..))
    · exact Owed.grow h.2
where
  /-- One more finished node takes nothing away. -/
  Owed.grow : ∀ {stack above}, Owed succ black above stack → Owed succ (v :: black) above stack
    | [], _, _ => trivial
    | (_, _) :: _, _, h =>
      ⟨fun u hu => (h.1 u hu).imp id (Or.imp (List.mem_cons_of_mem _) id), Owed.grow h.2⟩

/-- A walk that finds nothing finishes every node. -/
theorem nothing_found (succ : Nat → List Nat) (nodes : List Nat) (hc : Closed succ nodes)
    (roots white : List Nat) (stack : List (Nat × List Nat)) :
    white.Nodup → ∀ black, Settled succ black → Owed succ black none stack →
    (∀ v ∈ nodes, v ∈ white ∨ v ∈ path stack ∨ v ∈ black) →
    (∀ v ∈ white, v ∈ roots ∧ v ∈ nodes) → (∀ e ∈ stack, ∀ u ∈ e.2, u ∈ nodes) →
    every succ roots white stack = [] → ∃ done, Settled succ done ∧ ∀ v ∈ nodes, v ∈ done := by
  fun_induction every succ roots white stack with
  | case1 white =>
    intro fresh black s _ all left _ _
    refine ⟨black, s, fun v hv => ?_⟩
    rcases all v hv with h | h | h
    · cases (left v h).1
    · simp [path] at h
    · exact h
  | case2 white r roots m ih =>
    intro fresh black s _ all left _ h
    refine ih (fresh.erase r) black s ⟨fun u hu => .inl hu, trivial⟩ (fun v hv => ?_) (fun v hv => ?_) ?_ h
    · by_cases e : v = r
      · exact .inr (.inl (by simp [path, e]))
      · rcases all v hv with h | h | h
        · exact .inl ((List.mem_erase_of_ne e).2 h)
        · simp [path] at h
        · exact .inr (.inr h)
    · obtain ⟨h, inside⟩ := left v (List.mem_of_mem_erase hv)
      rcases List.mem_cons.1 h with rfl | h
      · exact (fresh.not_mem_erase hv).elim
      · exact ⟨h, inside⟩
    · intro e he u hu
      rw [List.mem_singleton] at he
      subst he
      exact hc r (left r m).2 u hu
  | case3 white r roots m ih =>
    intro fresh black s o all left inn h
    refine ih fresh black s o all (fun v hv => ⟨?_, (left v hv).2⟩) inn h
    rcases List.mem_cons.1 (left v hv).1 with rfl | h
    · exact (m hv).elim
    · exact h
  | case4 white v rest roots ih =>
    intro fresh black s o all left inn h
    refine ih fresh (v :: black) ⟨fun u hu => ?_, s⟩ (o.2.finish fun w e => (Option.some.inj e).symm)
      (fun w hw => ?_) left (fun e he => inn e (List.mem_cons_of_mem _ he)) h
    · rcases o.1 u hu with h | h | h
      · cases h
      · exact h
      · cases h
    · rcases all w hw with h | h | h
      · exact .inl h
      · rw [path_cons, List.mem_append, List.mem_singleton] at h
        rcases h with h | rfl
        · exact .inr (.inl h)
        · exact .inr (.inr (List.mem_cons_self ..))
      · exact .inr (.inr (List.mem_cons_of_mem _ h))
  | case5 => intro _ _ _ _ _ _ _ h; cases h
  | case6 white v u us rest roots m w ih =>
    intro fresh black s o all left inn h
    refine ih (fresh.erase u) black s ⟨fun x hx => .inl hx, fun x hx => ?_, o.2⟩ (fun x hx => ?_)
      (fun x hx => left x (List.mem_of_mem_erase hx)) (fun e he x hx => ?_) h
    · rcases o.1 x hx with h | h | h
      · rcases List.mem_cons.1 h with rfl | h
        · exact .inr (.inr rfl)
        · exact .inl h
      · exact .inr (.inl h)
      · cases h
    · by_cases e : x = u
      · exact .inr (.inl (by rw [path_cons, e]; simp))
      · rcases all x hx with h | h | h
        · exact .inl ((List.mem_erase_of_ne e).2 h)
        · rw [path_cons] at h
          exact .inr (.inl (by rw [path_cons, path_cons]; exact List.mem_append_left _ h))
        · exact .inr (.inr h)
    · rcases List.mem_cons.1 he with rfl | he
      · exact hc u (left u w).2 x hx
      · rcases List.mem_cons.1 he with rfl | he
        · exact inn _ (List.mem_cons_self ..) x (List.mem_cons_of_mem _ hx)
        · exact inn e (List.mem_cons_of_mem _ he) x hx
  | case7 white v u us rest roots m w ih =>
    intro fresh black s o all left inn h
    refine ih fresh black s ⟨fun x hx => ?_, o.2⟩ (fun x hx => ?_) left (fun e he x hx => ?_) h
    · rcases o.1 x hx with h | h | h
      · rcases List.mem_cons.1 h with rfl | h
        · rcases all x (inn _ (List.mem_cons_self ..) x (List.mem_cons_self ..)) with h | h | h
          · exact (w h).elim
          · exact (m h).elim
          · exact .inr (.inl h)
        · exact .inl h
      · exact .inr (.inl h)
      · cases h
    · have := all x hx
      rw [path_cons] at this ⊢
      exact this
    · rcases List.mem_cons.1 he with rfl | he
      · exact inn _ (List.mem_cons_self ..) x (List.mem_cons_of_mem _ hx)
      · exact inn e (List.mem_cons_of_mem _ he) x hx

/-- Asked for one or more, it reports none exactly when there is none. -/
theorem none_iff_acyclic {succ : Nat → List Nat} {nodes : List Nat} (hn : nodes.Nodup)
    (hc : Closed succ nodes) {limit : Nat} (hl : 0 < limit) :
    cycles succ limit nodes = [] ↔ Acyclic succ nodes := by
  constructor
  · intro h
    rw [cycles_cut, List.take_eq_nil_iff] at h
    obtain ⟨done, s, all⟩ := nothing_found succ nodes hc nodes nodes [] hn [] trivial trivial
      (fun v hv => .inl hv) (fun v hv => ⟨hv, hv⟩) (by simp) (h.resolve_left (by omega))
    exact fun v hv => s.acyclic v (all v hv)
  · intro no
    refine List.eq_nil_iff_forall_not_mem.2 fun c hm => ?_
    obtain ⟨⟨v, p, rfl, _, chain⟩, inside⟩ := each_reported_is_a_cycle hn hm
    exact no v (inside v (by simp)) chain.reach

/-- So it and `toposort` never disagree. -/
theorem none_iff_ordered {succ : Nat → List Nat} {nodes : List Nat} (hn : nodes.Nodup)
    (hc : Closed succ nodes) {limit : Nat} (hl : 0 < limit) :
    cycles succ limit nodes = [] ↔ ∃ order, toposort succ nodes = .sorted order :=
  (none_iff_acyclic hn hc hl).trans (ordered_iff_acyclic hn hc).symm

/-- Before the fix, asked for none it answered as a graph without cycles does,
here of a node pointing at itself. -/
theorem asked_for_none_it_proves_nothing :
    cycles (fun _ => [0]) 0 [0] = [] ∧ ¬ Acyclic (fun _ => [0]) [0] :=
  ⟨rfl, fun h => h 0 (by simp) (.one (by simp))⟩

end Drsg.Cycles
