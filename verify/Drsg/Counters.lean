/-!
A plane's summary counters: the `CounterDelta` a write transaction keeps in
`crates/dr-strange-core/src/api/mod.rs`, folded into the stored row at commit,
against `count` in `compute/catalog.rs`, which scans the plane.

Labels and edge types are numbers here. A map from a name to its count is a
function, an absent name reading 0: the row drops a count that reaches zero and
a scan never writes one, so the two maps are equal where the functions are.
-/

namespace Drsg.Counters

/-- `graph::distinct`: labels without repeats, in first-seen order. -/
def distinct (ls : List Nat) : List Nat :=
  ls.foldl (fun out l => if l ∈ out then out else out ++ [l]) []

/-- A stored node: its id and its labels, which a store written before labels
were a set may repeat. -/
structure Node where
  id : Nat
  labels : List Nat

/-- A stored edge. -/
structure Edge where
  id : Nat
  src : Nat
  dst : Nat
  ty : Nat

/-- A plane, and the next id of each kind. -/
structure Store where
  nodes : List Node := []
  edges : List Edge := []
  nextNode : Nat := 0
  nextEdge : Nat := 0

/-- `CounterDelta`: signed changes not yet committed. -/
structure Delta where
  nodes : Int := 0
  edges : Int := 0
  labels : Nat → Int := fun _ => 0
  types : Nat → Int := fun _ => 0

/-- `PlaneCounters`: the stored row. -/
structure Row where
  nodes : Nat := 0
  edges : Nat := 0
  labels : Nat → Nat := fun _ => 0
  types : Nat → Nat := fun _ => 0

/-- `*map.entry(k).or_default() += by`. -/
def bump (f : Nat → Int) (k : Nat) (by' : Int) : Nat → Int :=
  fun x => if x = k then f x + by' else f x

/-- `bump` for each name of a list. -/
def bumps (f : Nat → Int) (ks : List Nat) (by' : Int) : Nat → Int :=
  ks.foldl (fun f k => bump f k by') f

/-- One mutation of a write transaction. A bulk load is a run of these. -/
inductive Op where
  | node (labels : List Nat)
  | edge (src dst ty : Nat)
  | relabel (id : Nat) (labels : List Nat)
  | retype (id ty : Nat)
  | dropNode (id : Nat)
  | dropEdge (id : Nat)

/-- `get_node`. -/
def Store.node? (s : Store) (id : Nat) : Option Node := s.nodes.find? (·.id = id)

/-- `get_edge`. -/
def Store.edge? (s : Store) (id : Nat) : Option Edge := s.edges.find? (·.id = id)

/-- The edges `delete_node` counts out: the outgoing and the incoming, a
self-loop in both, each id once. -/
def incident (s : Store) (id : Nat) : List Nat :=
  distinct ((s.edges.filter (·.src = id)).map (·.id) ++ (s.edges.filter (·.dst = id)).map (·.id))

/-- One mutation, on the plane and on the delta. One that names an absent node
or edge changes neither. -/
def step : Store × Delta → Op → Store × Delta
  | (s, d), .node ls =>
    ({ s with nodes := s.nodes ++ [⟨s.nextNode, distinct ls⟩], nextNode := s.nextNode + 1 },
     { d with nodes := d.nodes + 1, labels := bumps d.labels (distinct ls) 1 })
  | (s, d), .edge a b t =>
    if (s.node? a).isSome ∧ (s.node? b).isSome then
      ({ s with edges := s.edges ++ [⟨s.nextEdge, a, b, t⟩], nextEdge := s.nextEdge + 1 },
       { d with edges := d.edges + 1, types := bump d.types t 1 })
    else (s, d)
  | (s, d), .relabel id ls =>
    match s.node? id with
    | none => (s, d)
    | some n =>
      ({ s with nodes := s.nodes.map fun m => if m.id = id then ⟨id, distinct ls⟩ else m },
       { d with labels := bumps (bumps d.labels (distinct n.labels) (-1)) (distinct ls) 1 })
  | (s, d), .retype id t =>
    match s.edge? id with
    | none => (s, d)
    | some e =>
      ({ s with edges := s.edges.map fun m => if m.id = id then { e with ty := t } else m },
       if e.ty = t then d else { d with types := bump (bump d.types e.ty (-1)) t 1 })
  | (s, d), .dropNode id =>
    match s.node? id with
    | none => (s, d)
    | some n =>
      let gone := (incident s id).filterMap fun e => (s.edge? e).map (·.ty)
      ({ s with
          nodes := s.nodes.filter (·.id ≠ id)
          edges := s.edges.filter fun e => ¬(e.src = id ∨ e.dst = id) },
       { nodes := d.nodes - 1
         edges := d.edges - gone.length
         labels := bumps d.labels (distinct n.labels) (-1)
         types := bumps d.types gone (-1) })
  | (s, d), .dropEdge id =>
    match s.edge? id with
    | none => (s, d)
    | some e =>
      ({ s with edges := s.edges.filter (·.id ≠ id) },
       { d with edges := d.edges - 1, types := bump d.types e.ty (-1) })

/-- `CounterDelta::apply`: the delta folded into the row, clamped at zero. -/
def apply (r : Row) (d : Delta) : Row where
  nodes := (r.nodes + d.nodes).toNat
  edges := (r.edges + d.edges).toNat
  labels := fun l => (r.labels l + d.labels l).toNat
  types := fun t => (r.types t + d.types t).toNat

/-- A write transaction: its mutations, and whether it commits or is dropped. -/
structure Txn where
  ops : List Op
  commits : Bool

/-- A transaction on a plane and its stored row. -/
def run : Store × Row → Txn → Store × Row
  | (s, r), t =>
    if t.commits then
      let (s', d) := t.ops.foldl step (s, {})
      (s', apply r d)
    else (s, r)

/-- `catalog::count`: the row a scan of the plane writes. -/
def scan (s : Store) : Row where
  nodes := s.nodes.length
  edges := s.edges.length
  labels := fun l =>
    (s.nodes.foldl (fun f n => bumps f (distinct n.labels) 1) (fun _ => 0) l).toNat
  types := fun t => (s.edges.foldl (fun f e => bump f e.ty 1) (fun _ => 0) t).toNat

/-- How many nodes carry a label. -/
def carrying (s : Store) (l : Nat) : Nat := s.nodes.countP (fun n => decide (l ∈ n.labels))

/-- How many edges have a type. -/
def typed (s : Store) (t : Nat) : Nat := s.edges.countP (fun e => decide (e.ty = t))

/-! ### Names counted once -/

/-- `distinct`'s loop keeps its list free of repeats and adds what it reads. -/
theorem distinct_go (ls : List Nat) : ∀ out : List Nat, out.Nodup →
    (ls.foldl (fun out l => if l ∈ out then out else out ++ [l]) out).Nodup ∧
    ∀ x, x ∈ ls.foldl (fun out l => if l ∈ out then out else out ++ [l]) out ↔
      x ∈ out ∨ x ∈ ls := by
  induction ls with
  | nil => intro out h; simpa using h
  | cons l ls ih =>
    intro out h
    simp only [List.foldl_cons]
    by_cases hl : l ∈ out
    · rw [ite_eq_left hl]
      refine ⟨(ih out h).1, fun x => ?_⟩
      rw [(ih out h).2, List.mem_cons]
      constructor
      · rintro (h | h) <;> simp [h]
      · rintro (h | rfl | h) <;> simp_all
    · rw [ite_eq_right hl]
      have hn : (out ++ [l]).Nodup := by
        rw [List.nodup_append]
        refine ⟨h, by simp, ?_⟩
        intro a ha b hb hab
        simp only [List.mem_singleton] at hb
        exact hl (hb ▸ hab ▸ ha)
      refine ⟨(ih _ hn).1, fun x => ?_⟩
      rw [(ih _ hn).2]
      simp [or_assoc]

/-- `distinct` repeats nothing. -/
theorem distinct_nodup (ls : List Nat) : (distinct ls).Nodup := (distinct_go ls [] .nil).1

/-- `distinct` keeps every name. -/
theorem mem_distinct {ls : List Nat} {x : Nat} : x ∈ distinct ls ↔ x ∈ ls := by
  have := (distinct_go ls [] .nil).2 x
  simpa [distinct] using this

/-- `bumps` adds to a name once for each time the list holds it. -/
theorem bumps_apply (ks : List Nat) (c : Int) : ∀ (f : Nat → Int) (x : Nat),
    bumps f ks c x = f x + c * (ks.count x : Int) := by
  induction ks with
  | nil => intro f x; simp [bumps]
  | cons k ks ih =>
    intro f x
    have := ih (bump f k c) x
    simp only [bumps, List.foldl_cons] at this ⊢
    rw [this, List.count_cons]
    by_cases h : x = k
    · subst h; simp [bump, Int.mul_add]; omega
    · have h' : ¬k = x := fun e => h e.symm
      simp [bump, h, h']

/-- 1 where a proposition holds. -/
def one (p : Prop) [Decidable p] : Int := if p then 1 else 0

/-- A node's labels move each count it carries by one. -/
theorem bumps_distinct (f : Nat → Int) (ls : List Nat) (c : Int) (x : Nat) :
    bumps f (distinct ls) c x = f x + c * one (x ∈ ls) := by
  rw [bumps_apply, (distinct_nodup ls).count]
  simp only [mem_distinct, one]
  split <;> simp

/-! ### Counts of a list as it changes -/

/-- Dropping the one entry with an id takes that entry out of a count. -/
theorem countP_drop {α : Type} (key : α → Nat) (p : α → Bool) : ∀ {l : List α} {a : α},
    (l.map key).Nodup → a ∈ l →
    ((l.filter (fun x => key x ≠ key a)).countP p : Int) = l.countP p - one (p a) := by
  intro l
  induction l with
  | nil => intro a _ h; simp at h
  | cons b l ih =>
    intro a hn ha
    simp only [List.map_cons, List.nodup_cons, List.mem_map, not_exists, not_and] at hn
    rcases List.mem_cons.1 ha with rfl | ha
    · have : l.filter (fun x => decide (key x ≠ key a)) = l :=
        List.filter_eq_self.2 fun x hx => by simpa using hn.1 x hx
      rw [List.filter_cons_of_neg (by simp), this, List.countP_cons]
      simp only [one]; split <;> simp_all
    · have hb : key b ≠ key a := fun e => hn.1 a ha e.symm
      rw [List.filter_cons_of_pos (by simpa using hb), List.countP_cons, List.countP_cons]
      have := ih hn.2 ha
      omega

/-- Rewriting the one entry with an id swaps the old for the new in a count. -/
theorem countP_swap {α : Type} (key : α → Nat) (p : α → Bool) (b : α) : ∀ {l : List α} {a : α},
    (l.map key).Nodup → a ∈ l →
    ((l.map (fun x => if key x = key a then b else x)).countP p : Int) =
      l.countP p - one (p a) + one (p b) := by
  intro l
  induction l with
  | nil => intro a _ h; simp at h
  | cons c l ih =>
    intro a hn ha
    simp only [List.map_cons, List.nodup_cons, List.mem_map, not_exists, not_and] at hn
    rcases List.mem_cons.1 ha with rfl | ha
    · have : l.map (fun x => if key x = key a then b else x) = l := by
        conv => rhs; rw [← List.map_id l]
        exact List.map_congr_left fun x hx => ite_eq_right (hn.1 x hx)
      rw [List.map_cons, this, ite_eq_left rfl, List.countP_cons, List.countP_cons]
      simp only [one]; split <;> split <;> simp_all <;> omega
    · have hb : key c ≠ key a := fun e => hn.1 a ha e.symm
      rw [List.map_cons, ite_eq_right hb, List.countP_cons, List.countP_cons]
      have := ih hn.2 ha
      omega

/-- A count splits over a test and its negation. -/
theorem countP_split {α : Type} (p q : α → Bool) (l : List α) :
    (l.filter q).countP p + (l.filter (fun x => !q x)).countP p = l.countP p := by
  induction l with
  | nil => rfl
  | cons a l ih =>
    cases hq : q a <;> simp [hq, List.countP_cons] <;> omega

/-- An entry is found by its id. -/
theorem find_key {α : Type} (key : α → Nat) : ∀ {l : List α} {a : α},
    (l.map key).Nodup → a ∈ l → l.find? (fun x => key x = key a) = some a := by
  intro l
  induction l with
  | nil => intro a _ h; simp at h
  | cons b l ih =>
    intro a hn ha
    simp only [List.map_cons, List.nodup_cons, List.mem_map, not_exists, not_and] at hn
    rcases List.mem_cons.1 ha with rfl | ha
    · simp
    · have hb : key b ≠ key a := fun e => hn.1 a ha e.symm
      rw [List.find?_cons_of_neg (by simpa using hb)]
      exact ih hn.2 ha

/-! ### The plane keeps its ids apart -/

/-- Ids are never reused: each is below the next, and no two are equal. -/
structure Ids (s : Store) : Prop where
  nodes : (s.nodes.map (·.id)).Nodup
  edges : (s.edges.map (·.id)).Nodup
  nodesLt : ∀ n ∈ s.nodes, n.id < s.nextNode
  edgesLt : ∀ e ∈ s.edges, e.id < s.nextEdge

/-- What a found node is. -/
theorem node?_some {s : Store} {id : Nat} {n : Node} (h : s.node? id = some n) :
    n ∈ s.nodes ∧ n.id = id :=
  ⟨List.mem_of_find?_eq_some h, by simpa using List.find?_some h⟩

/-- What a found edge is. -/
theorem edge?_some {s : Store} {id : Nat} {e : Edge} (h : s.edge? id = some e) :
    e ∈ s.edges ∧ e.id = id :=
  ⟨List.mem_of_find?_eq_some h, by simpa using List.find?_some h⟩

/-- A fresh id keeps a list's ids apart. -/
theorem nodup_push {α : Type} (key : α → Nat) {l : List α} {a : α} (h : (l.map key).Nodup)
    (hlt : ∀ x ∈ l, key x < key a) : ((l ++ [a]).map key).Nodup := by
  rw [List.map_append, List.nodup_append]
  refine ⟨h, by simp, ?_⟩
  intro x hx y hy hxy
  obtain ⟨z, hz, rfl⟩ := List.mem_map.1 hx
  simp only [List.map_cons, List.map_nil, List.mem_singleton] at hy
  have := hlt z hz
  omega

/-- Dropping entries keeps a list's ids apart. -/
theorem nodup_filter {α : Type} (key : α → Nat) (q : α → Bool) {l : List α}
    (h : (l.map key).Nodup) : ((l.filter q).map key).Nodup :=
  h.sublist (List.Sublist.map _ List.filter_sublist)

/-- Rewriting an entry under its own id leaves the ids alone. -/
theorem map_key_swap {α : Type} (key : α → Nat) (id : Nat) (b : α) (hb : key b = id)
    (l : List α) : (l.map (fun x => if key x = id then b else x)).map key = l.map key := by
  rw [List.map_map]
  refine List.map_congr_left fun x _ => ?_
  simp only [Function.comp]
  split <;> simp_all

/-! ### Each mutation moves the delta by what it changed -/

/-- Looking up entries that are all there maps them. -/
theorem filterMap_found {α β : Type} {g : α → Option β} {f : α → β} : ∀ {l : List α},
    (∀ a ∈ l, g a = some (f a)) → l.filterMap g = l.map f := by
  intro l
  induction l with
  | nil => intro _; rfl
  | cons a l ih =>
    intro h
    rw [List.filterMap_cons_some (h a List.mem_cons_self), List.map_cons,
      ih fun b hb => h b (List.mem_cons_of_mem _ hb)]

/-- The edges counted out are those that touch the node, each once. -/
theorem incident_types {s : Store} (hs : Ids s) (id : Nat) :
    ((incident s id).filterMap fun e => (s.edge? e).map (·.ty)).Perm
      ((s.edges.filter fun e => decide (e.src = id ∨ e.dst = id)).map (·.ty)) := by
  have hp : (incident s id).Perm
      ((s.edges.filter fun e => decide (e.src = id ∨ e.dst = id)).map (·.id)) := by
    refine (List.perm_ext_iff_of_nodup (distinct_nodup _) (nodup_filter _ _ hs.edges)).2 ?_
    intro x
    simp only [mem_distinct, List.mem_append, List.mem_map, List.mem_filter,
      decide_eq_true_eq]
    constructor
    · rintro (⟨e, ⟨h, h'⟩, rfl⟩ | ⟨e, ⟨h, h'⟩, rfl⟩)
      · exact ⟨e, ⟨h, .inl h'⟩, rfl⟩
      · exact ⟨e, ⟨h, .inr h'⟩, rfl⟩
    · rintro ⟨e, ⟨h, h' | h'⟩, rfl⟩
      · exact .inl ⟨e, ⟨h, h'⟩, rfl⟩
      · exact .inr ⟨e, ⟨h, h'⟩, rfl⟩
  refine (hp.filterMap _).trans (.of_eq ?_)
  rw [List.filterMap_map]
  refine filterMap_found fun e he => ?_
  have := find_key Edge.id hs.edges (List.mem_filter.1 he).1
  simp only [Function.comp, Store.edge?, this, Option.map_some]

/-- The delta is what the plane changed by since `s₀`. -/
structure Balanced (s₀ : Store) (x : Store × Delta) : Prop where
  ids : Ids x.1
  nodes : (x.1.nodes.length : Int) = s₀.nodes.length + x.2.nodes
  edges : (x.1.edges.length : Int) = s₀.edges.length + x.2.edges
  labels : ∀ l, (carrying x.1 l : Int) = carrying s₀ l + x.2.labels l
  types : ∀ t, (typed x.1 t : Int) = typed s₀ t + x.2.types t

/-- A length is a count of everything. -/
theorem length_countP {α : Type} (l : List α) : l.length = l.countP (fun _ => true) := by simp

/-- Every mutation keeps the delta balanced. -/
theorem step_balanced {s₀ : Store} {x : Store × Delta} (h : Balanced s₀ x) (op : Op) :
    Balanced s₀ (step x op) := by
  obtain ⟨s, d⟩ := x
  obtain ⟨hi, hn, he, hl, ht⟩ := h
  simp only at hi hn he hl ht
  cases op with
  | node ls =>
    refine ⟨⟨nodup_push Node.id hi.nodes hi.nodesLt, hi.edges, ?_, hi.edgesLt⟩, ?_, he, ?_, ht⟩
    · intro n hm
      simp only [step, List.mem_append, List.mem_singleton] at hm ⊢
      rcases hm with hm | rfl
      · have := hi.nodesLt n hm; omega
      · simp
    · simp only [step, List.length_append, List.length_singleton]; omega
    · intro l
      have := hl l
      simp only [step, carrying, List.countP_append, List.countP_singleton, bumps_distinct,
        mem_distinct, one, decide_eq_true_eq] at this ⊢
      split <;> omega
  | edge a b t =>
    simp only [step]
    split
    · refine ⟨⟨hi.nodes, nodup_push Edge.id hi.edges hi.edgesLt, hi.nodesLt, ?_⟩, hn, ?_, hl, ?_⟩
      · intro e hm
        simp only [List.mem_append, List.mem_singleton] at hm ⊢
        rcases hm with hm | rfl
        · have := hi.edgesLt e hm; omega
        · simp
      · simp only [List.length_append, List.length_singleton]; omega
      · intro x
        have := ht x
        simp only [typed, List.countP_append, List.countP_singleton, bump,
          decide_eq_true_eq] at this ⊢
        by_cases hx : x = t
        · simp [hx] at this ⊢; omega
        · have hx' : ¬t = x := fun e => hx e.symm
          simp [hx, hx'] at this ⊢; omega
    · exact ⟨hi, hn, he, hl, ht⟩
  | relabel id ls =>
    simp only [step]
    split
    · exact ⟨hi, hn, he, hl, ht⟩
    · rename_i n hf
      obtain ⟨hm, rfl⟩ := node?_some hf
      refine ⟨⟨?_, hi.edges, ?_, hi.edgesLt⟩, by simpa using hn, he, ?_, ht⟩
      · exact (congrArg List.Nodup
          (map_key_swap Node.id n.id ⟨n.id, distinct ls⟩ rfl s.nodes)).mpr hi.nodes
      · intro m hm'
        obtain ⟨m', h', rfl⟩ := List.mem_map.1 hm'
        split
        · exact hi.nodesLt n hm
        · exact hi.nodesLt m' h'
      · intro l
        have h1 := hl l
        have h2 := countP_swap Node.id (fun m => decide (l ∈ m.labels)) ⟨n.id, distinct ls⟩
          hi.nodes hm
        simp only [carrying, bumps_distinct, mem_distinct, decide_eq_true_eq] at h1 h2 ⊢
        rw [h2]; omega
  | retype id t =>
    simp only [step]
    split
    · exact ⟨hi, hn, he, hl, ht⟩
    · rename_i e hf
      obtain ⟨hm, rfl⟩ := edge?_some hf
      refine ⟨⟨hi.nodes, ?_, hi.nodesLt, ?_⟩, ?_, ?_, ?_, ?_⟩
      · exact (congrArg List.Nodup
          (map_key_swap Edge.id e.id { e with ty := t } rfl s.edges)).mpr hi.edges
      · intro m hm'
        obtain ⟨m', h', rfl⟩ := List.mem_map.1 hm'
        split
        · exact hi.edgesLt e hm
        · exact hi.edgesLt m' h'
      · split <;> exact hn
      · split <;> simpa using he
      · split <;> exact hl
      · intro x
        have h1 := ht x
        have h2 := countP_swap Edge.id (fun m => decide (m.ty = x)) { e with ty := t } hi.edges hm
        simp only [typed, decide_eq_true_eq] at h1 h2 ⊢
        rw [h2]
        have e1 : (e.ty = x) = (x = e.ty) := propext eq_comm
        have e2 : (t = x) = (x = t) := propext eq_comm
        simp only [one, e1, e2]
        by_cases hs : e.ty = t
        · rw [ite_eq_left hs, hs]; omega
        · rw [ite_eq_right hs]
          simp only [bump]
          split <;> split <;> omega
  | dropNode id =>
    simp only [step]
    split
    · exact ⟨hi, hn, he, hl, ht⟩
    · rename_i n hf
      obtain ⟨hm, rfl⟩ := node?_some hf
      have hp := incident_types hi n.id
      have hsplit := fun p : Edge → Bool =>
        countP_split p (fun e => decide (e.src = n.id ∨ e.dst = n.id)) s.edges
      refine ⟨⟨nodup_filter _ _ hi.nodes, nodup_filter _ _ hi.edges,
        fun m h => hi.nodesLt m (List.mem_filter.1 h).1,
        fun m h => hi.edgesLt m (List.mem_filter.1 h).1⟩, ?_, ?_, ?_, ?_⟩
      · have := countP_drop Node.id (fun _ => true) hi.nodes hm
        simp only [← length_countP, one, ite_true] at this
        simp only at this ⊢
        omega
      · have := hsplit fun _ => true
        simp only [← length_countP] at this
        simp only [hp.length_eq, List.length_map, decide_not] at this ⊢
        omega
      · intro l
        have h1 := hl l
        have h2 := countP_drop Node.id (fun m => decide (l ∈ m.labels)) hi.nodes hm
        simp only [carrying, bumps_distinct, decide_eq_true_eq] at h1 h2 ⊢
        rw [h2]; omega
      · intro x
        have h1 := ht x
        have h2 := hsplit fun e => decide (e.ty = x)
        have h3 : ((s.edges.filter fun e => decide (e.src = n.id ∨ e.dst = n.id)).map
            (·.ty)).count x = (s.edges.filter fun e =>
              decide (e.src = n.id ∨ e.dst = n.id)).countP (fun e => decide (e.ty = x)) := by
          rw [List.count, List.countP_map]; rfl
        simp only [typed, bumps_apply, hp.count_eq, h3, decide_not] at h1 h2 ⊢
        omega
  | dropEdge id =>
    simp only [step]
    split
    · exact ⟨hi, hn, he, hl, ht⟩
    · rename_i e hf
      obtain ⟨hm, rfl⟩ := edge?_some hf
      refine ⟨⟨hi.nodes, nodup_filter _ _ hi.edges, hi.nodesLt,
        fun m h => hi.edgesLt m (List.mem_filter.1 h).1⟩, hn, ?_, hl, ?_⟩
      · have := countP_drop Edge.id (fun _ => true) hi.edges hm
        simp only [← length_countP, one, ite_true] at this
        simp only at this ⊢
        omega
      · intro x
        have h1 := ht x
        have h2 := countP_drop Edge.id (fun m => decide (m.ty = x)) hi.edges hm
        have e1 : (e.ty = x) = (x = e.ty) := propext eq_comm
        simp only [typed, decide_eq_true_eq, one, e1] at h1 h2 ⊢
        rw [h2]
        simp only [bump]
        split <;> omega

/-! ### The row is a scan -/

/-- A scan counts, under each label, the nodes that carry it, a label named
twice included, and under each type its edges. -/
theorem scan_counts (s : Store) :
    (∀ l, (scan s).labels l = carrying s l) ∧ ∀ t, (scan s).types t = typed s t := by
  have hl : ∀ (ns : List Node) (f : Nat → Int) (l : Nat),
      ns.foldl (fun f n => bumps f (distinct n.labels) 1) f l =
        f l + ns.countP (fun n => decide (l ∈ n.labels)) := by
    intro ns
    induction ns with
    | nil => intro f l; simp
    | cons n ns ih =>
      intro f l
      rw [List.foldl_cons, ih, bumps_distinct, List.countP_cons]
      simp only [one, decide_eq_true_eq]
      split <;> omega
  have ht : ∀ (es : List Edge) (f : Nat → Int) (t : Nat),
      es.foldl (fun f e => bump f e.ty 1) f t =
        f t + es.countP (fun e => decide (e.ty = t)) := by
    intro es
    induction es with
    | nil => intro f t; simp
    | cons e es ih =>
      intro f t
      have e1 : (e.ty = t) = (t = e.ty) := propext eq_comm
      rw [List.foldl_cons, ih, List.countP_cons]
      simp only [bump, decide_eq_true_eq, e1]
      split <;> omega
  constructor
  · intro l; simp only [scan, hl, carrying]; omega
  · intro t; simp only [scan, ht, typed]; omega

/-- A transaction's mutations keep the delta balanced. -/
theorem ops_balanced {s₀ : Store} (ops : List Op) : ∀ {x : Store × Delta}, Balanced s₀ x →
    Balanced s₀ (ops.foldl step x) := by
  induction ops with
  | nil => intro x h; exact h
  | cons op ops ih => intro x h; exact ih (step_balanced h op)

/-- On a plane whose row is its scan, a transaction leaves the row its scan. -/
theorem run_scan {s : Store} (hs : Ids s) (t : Txn) :
    Ids (run (s, scan s) t).1 ∧ (run (s, scan s) t).2 = scan (run (s, scan s) t).1 := by
  simp only [run]
  split
  · have h := ops_balanced t.ops (x := (s, {})) (s₀ := s)
      ⟨hs, by simp, by simp, by simp, by simp⟩
    refine ⟨h.ids, ?_⟩
    generalize t.ops.foldl step (s, {}) = x at h
    have e : ∀ {a b : Row}, a.nodes = b.nodes → a.edges = b.edges → a.labels = b.labels →
        a.types = b.types → a = b := by
      rintro ⟨⟩ ⟨⟩ rfl rfl rfl rfl; rfl
    refine e ?_ ?_ (funext fun l => ?_) (funext fun u => ?_)
    · have := h.nodes; simp only [apply, scan]; omega
    · have := h.edges; simp only [apply, scan]; omega
    · have := h.labels l
      simp only [apply, (scan_counts s).1, (scan_counts x.1).1]; omega
    · have := h.types u
      simp only [apply, (scan_counts s).2, (scan_counts x.1).2]; omega
  · exact ⟨hs, rfl⟩

/-- After any transactions, committed or dropped, on a new plane, the stored
row is what a scan of the plane would write. -/
theorem counters_are_scan (ts : List Txn) :
    (ts.foldl run ({}, {})).2 = scan (ts.foldl run ({}, {})).1 := by
  have go : ∀ (ts : List Txn) (x : Store × Row), Ids x.1 → x.2 = scan x.1 →
      (ts.foldl run x).2 = scan (ts.foldl run x).1 := by
    intro ts
    induction ts with
    | nil => intro x _ h; exact h
    | cons t ts ih =>
      rintro ⟨s, r⟩ hi hr
      simp only at hi hr
      subst hr
      exact ih _ (run_scan hi t).1 (run_scan hi t).2
  exact go ts ({}, {}) ⟨.nil, .nil, by simp, by simp⟩ rfl

/-- Clamping at zero never acts: no committed delta takes a count below it. -/
theorem never_clamped {s : Store} (hs : Ids s) (ops : List Op) :
    let d := (ops.foldl step (s, {})).2
    0 ≤ (scan s).nodes + d.nodes ∧ 0 ≤ (scan s).edges + d.edges ∧
      (∀ l, 0 ≤ (scan s).labels l + d.labels l) ∧ ∀ t, 0 ≤ (scan s).types t + d.types t := by
  have h := ops_balanced ops (x := (s, {})) (s₀ := s)
    ⟨hs, by simp, by simp, by simp, by simp⟩
  refine ⟨?_, ?_, fun l => ?_, fun t => ?_⟩
  · have := h.nodes; simp only [scan]; omega
  · have := h.edges; simp only [scan]; omega
  · have := h.labels l; rw [(scan_counts s).1]; omega
  · have := h.types t; rw [(scan_counts s).2]; omega

/-- Counting each name a node was given, as the code did, counts one node twice
under a label named twice. -/
theorem named_twice_counted_twice :
    bumps (fun _ => 0) [0, 0] 1 0 = 2 ∧ carrying { nodes := [⟨0, [0, 0]⟩] } 0 = 1 := by
  decide

end Drsg.Counters
