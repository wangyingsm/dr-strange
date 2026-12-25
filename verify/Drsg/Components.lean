/-!
Connected components: `connected_components` and its `UnionFind` in
`crates/dr-strange-core/src/compute/algo.rs`.

Each node has a parent, a root its own. `find` climbs to the root, pointing each
node it passes at its grandparent, and `union` hangs the smaller of two trees
under the root of the other. The claims: two nodes are given one component
exactly when edges join them, whichever way each points
(`one_component_iff_joined`); a component is named by its smallest node
(`named_by_the_smallest`); every node is answered once, in ascending order
(`every_node_once`); and the count is the number of components
(`the_count_is_of_components`).

After the last union the code still shortens paths as it reads the roots off.
That moves no root (`halve`), so the model reads them all off one forest.
-/

namespace Drsg.Components

/-- A forest: each node's parent, and the size of the tree under each root. -/
structure Forest where
  parent : Nat → Nat
  size : Nat → Nat

/-- Every node alone. -/
def alone : Forest := ⟨id, fun _ => 1⟩

/-- `p` with `x`'s parent made `y`. -/
def hang (p : Nat → Nat) (x y : Nat) : Nat → Nat := fun z => if z = x then y else p z

/-- `UnionFind::find`: the parents after it, and the root. -/
def find (p : Nat → Nat) : Nat → Nat → (Nat → Nat) × Nat
  | 0, x => (p, x)
  | fuel + 1, x => if p x = x then (p, x) else find (hang p x (p (p x))) fuel (p (p x))

/-- `UnionFind::union`. -/
def union (fuel : Nat) (f : Forest) (e : Nat × Nat) : Forest :=
  let a := find f.parent fuel e.1
  let b := find a.1 fuel e.2
  if a.2 = b.2 then { f with parent := b.1 } else
    let (big, small) := if f.size a.2 ≥ f.size b.2 then (a.2, b.2) else (b.2, a.2)
    { parent := hang b.1 small big
      size := fun z => if z = big then f.size big + f.size small else f.size z }

/-- The forest all the edges make. -/
def forest (es : List (Nat × Nat)) : Forest := es.foldl (union es.length) alone

/-- A node's root in it. -/
def root (es : List (Nat × Nat)) (x : Nat) : Nat := (find (forest es).parent es.length x).2

/-- The smallest node under one root with `x`. -/
def name (nodes : List Nat) (es : List (Nat × Nat)) (x : Nat) : Nat :=
  ((nodes.filter fun y => root es y = root es x).min?).getD x

/-- `connected_components`: each node with its component, and how many there are. -/
def components (nodes : List Nat) (es : List (Nat × Nat)) : List (Nat × Nat) × Nat :=
  ((nodes.mergeSort fun a b => decide (a ≤ b)).map fun x => (x, name nodes es x),
    (nodes.filter fun x => root es x = x).length)

/-- `r` is the root over `x`, `k` parents up. -/
inductive Up (p : Nat → Nat) : Nat → Nat → Nat → Prop
  | root {r : Nat} : p r = r → Up p r r 0
  | step {x r k : Nat} : p x ≠ x → Up p (p x) r k → Up p x r (k + 1)

theorem Up.top {p : Nat → Nat} {x r k : Nat} (h : Up p x r k) : p r = r := by
  induction h with
  | root h => exact h
  | step _ _ ih => exact ih

/-- A node has one root. -/
theorem Up.one {p : Nat → Nat} {x r k : Nat} (h : Up p x r k) :
    ∀ {r' k'}, Up p x r' k' → r = r' := by
  induction h with
  | root e => intro r' k' h; cases h with
    | root => rfl
    | step n _ => exact (n e).elim
  | step n _ ih => intro r' k' h; cases h with
    | root e => exact (n e).elim
    | step _ h => exact ih h

/-- Pointing a node at its grandparent moves no root, and lengthens no path. -/
theorem halve {p : Nat → Nat} {x : Nat} (hx : p x ≠ x) {y r k : Nat} (h : Up p y r k) :
    ∃ k' ≤ k, Up (hang p x (p (p x))) y r k' := by
  induction h with
  | @root r e =>
    have : r ≠ x := fun h => hx (h ▸ e)
    exact ⟨0, Nat.le_refl _, .root (by simp [hang, this, e])⟩
  | @step y r k n h ih =>
    obtain ⟨k', le, h'⟩ := ih
    by_cases e : y = x
    · subst e
      cases h' with
      | root top =>
        have same : p (p y) = p y := by simpa [hang, hx] using top
        exact ⟨1, by omega, .step (by simp [hang, same, hx]) (by
          simp only [hang, ite_true, same]; exact .root (by simp [hang, hx, same]))⟩
      | @step _ _ k'' n' h'' =>
        have up : hang p y (p (p y)) (p y) = p (p y) := by simp [hang, hx]
        rw [up] at h''
        by_cases loop : p (p y) = y
        · rw [loop] at h''
          exact ⟨k'', by omega, by rw [loop]; exact h''⟩
        · exact ⟨k'' + 1, by omega, .step (by simp [hang, loop]) (by
            simp only [hang, ite_true]; exact h'')⟩
    · have up : hang p x (p (p x)) y = p y := by simp [hang, e]
      exact ⟨k' + 1, by omega, .step (by rw [up]; exact n) (by rw [up]; exact h')⟩

/-- `find` answers the root, moves none, and lengthens no path. -/
theorem find_spec : ∀ {fuel : Nat} {p : Nat → Nat} {x r k : Nat}, Up p x r k → k ≤ fuel →
    (find p fuel x).2 = r ∧
      ∀ {y r k}, Up p y r k → ∃ k' ≤ k, Up (find p fuel x).1 y r k'
  | 0, p, x, r, k, h, le => by
    cases h with
    | root => exact ⟨rfl, fun h => ⟨_, Nat.le_refl _, h⟩⟩
    | step => omega
  | fuel + 1, p, x, r, k, h, le => by
    rw [find]
    split
    · rename_i e
      exact ⟨(Up.root e).one h, fun h => ⟨_, Nat.le_refl _, h⟩⟩
    · rename_i n
      cases h with
      | root e => exact (n e).elim
      | step _ h =>
        have above : ∃ j ≤ fuel, Up p (p (p x)) r j := by
          cases h with
          | root e => exact ⟨0, by omega, by rw [e]; exact .root e⟩
          | step _ h => exact ⟨_, by omega, h⟩
        obtain ⟨j, hj, above⟩ := above
        obtain ⟨j', hj', above⟩ := halve n above
        obtain ⟨found, kept⟩ := find_spec above (by omega : j' ≤ fuel)
        refine ⟨found, fun h => ?_⟩
        obtain ⟨a, ha, h⟩ := halve n h
        obtain ⟨b, hb, h⟩ := kept h
        exact ⟨b, by omega, h⟩

/-- Hanging one root under another moves the nodes under it there, one parent
further from their root. -/
theorem link {p : Nat → Nat} {small big : Nat} (hs : p small = small) (hb : p big = big)
    (ne : small ≠ big) {y r k : Nat} (h : Up p y r k) :
    ∃ k' ≤ k + 1, Up (hang p small big) y (if r = small then big else r) k' := by
  have top : Up (hang p small big) big big 0 := .root (by simp [hang, Ne.symm ne, hb])
  induction h with
  | @root r e =>
    split
    · rename_i e'; subst e'
      exact ⟨1, by omega, .step (by simp [hang, Ne.symm ne]) (by simpa [hang] using top)⟩
    · rename_i n; exact ⟨0, by omega, .root (by simp [hang, n, e])⟩
  | @step y r k n _ ih =>
    obtain ⟨k', le, h⟩ := ih
    have up : hang p small big y = p y := by
      have : y ≠ small := fun e => n (e ▸ hs)
      simp [hang, this]
    exact ⟨k' + 1, by omega, .step (by rw [up]; exact n) (by rw [up]; exact h)⟩

/-- `a` and `b` are joined by edges, each followed either way. -/
inductive Joined (es : List (Nat × Nat)) : Nat → Nat → Prop
  | refl (a : Nat) : Joined es a a
  | edge {a b : Nat} : (a, b) ∈ es → Joined es a b
  | symm {a b : Nat} : Joined es a b → Joined es b a
  | trans {a b c : Nat} : Joined es a b → Joined es b c → Joined es a c

theorem Joined.more {es es' : List (Nat × Nat)} (sub : ∀ e ∈ es, e ∈ es') {a b : Nat}
    (h : Joined es a b) : Joined es' a b := by
  induction h with
  | refl => exact .refl _
  | edge h => exact .edge (sub _ h)
  | symm _ ih => exact .symm ih
  | trans _ _ h1 h2 => exact .trans h1 h2

/-- The forest of the edges seen so far: every node has a root no further up than
there are edges, and two share one exactly when those edges join them. -/
structure Of (p : Nat → Nat) (es : List (Nat × Nat)) : Prop where
  up : ∀ x, ∃ r k, k ≤ es.length ∧ Up p x r k
  joined : ∀ {x y r r' k k'}, Up p x r k → Up p y r' k' → (r = r' ↔ Joined es x y)

theorem Of.union {f : Forest} {es : List (Nat × Nat)} {fuel : Nat} (O : Of f.parent es)
    (hf : es.length ≤ fuel) (e : Nat × Nat) : Of (union fuel f e).parent (es ++ [e]) := by
  obtain ⟨a, b⟩ := e
  obtain ⟨ra, ka, la, ua⟩ := O.up a
  obtain ⟨rb, kb, lb, ub⟩ := O.up b
  obtain ⟨fa, keepa⟩ := find_spec ua (by omega : ka ≤ fuel)
  obtain ⟨kb', lb', ub'⟩ := keepa ub
  obtain ⟨fb, keepb⟩ := find_spec ub' (by omega : kb' ≤ fuel)
  have keep : ∀ {y r k}, Up f.parent y r k →
      ∃ k' ≤ k, Up (find (find f.parent fuel a).1 fuel b).1 y r k' := by
    intro y r k h
    obtain ⟨i, hi, h⟩ := keepa h
    obtain ⟨j, hj, h⟩ := keepb h
    exact ⟨j, by omega, h⟩
  have grow : ∀ {x y}, Joined es x y → Joined (es ++ [(a, b)]) x y :=
    Joined.more fun e h => List.mem_append_left _ h
  have new : Joined (es ++ [(a, b)]) a b := .edge (by simp)
  have olds : ∀ {x r r' : Nat}, (∃ k, Up f.parent x r k) → (∃ k, Up f.parent x r' k) → r = r' :=
    fun ⟨_, h⟩ ⟨_, h'⟩ => h.one h'
  -- Either way a root goes to one place, and the two of `a` and `b` to the same.
  have finish : ∀ (q g : Nat → Nat),
      (∀ {y r k}, Up f.parent y r k → ∃ k' ≤ k + 1, Up q y (g r) k') →
      (∀ {r r'}, g r = g r' → r = r' ∨ (r = ra ∧ r' = rb) ∨ (r = rb ∧ r' = ra)) →
      g ra = g rb → Of q (es ++ [(a, b)]) := by
    intro q g move apart same
    have at_ : ∀ {x r k}, Up q x r k → ∃ r₀ k₀, Up f.parent x r₀ k₀ ∧ r = g r₀ := by
      intro x r k h
      obtain ⟨r₀, k₀, _, h₀⟩ := O.up x
      obtain ⟨_, _, h'⟩ := move h₀
      exact ⟨r₀, k₀, h₀, h.one h'⟩
    refine ⟨fun x => ?_, fun {x y r r' k k'} hx hy => ?_⟩
    · obtain ⟨r, k, l, h⟩ := O.up x
      obtain ⟨k', l', h⟩ := move h
      exact ⟨g r, k', by rw [List.length_append]; simp only [List.length_singleton]; omega, h⟩
    · obtain ⟨r₀, k₀, ux, rfl⟩ := at_ hx
      obtain ⟨r₁, k₁, uy, rfl⟩ := at_ hy
      constructor
      · intro e
        rcases apart e with e | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩
        · exact grow ((O.joined ux uy).1 e)
        · exact .trans (grow ((O.joined ux ua).1 rfl)) (.trans new (grow ((O.joined ub uy).1 rfl)))
        · exact .trans (grow ((O.joined ux ub).1 rfl))
            (.trans new.symm (grow ((O.joined ua uy).1 rfl)))
      · intro j
        have all : ∀ {x y}, Joined (es ++ [(a, b)]) x y → ∀ {r₀ r₁ k₀ k₁}, Up f.parent x r₀ k₀ →
            Up f.parent y r₁ k₁ → g r₀ = g r₁ := by
          intro x y j
          induction j with
          | refl => intro r₀ r₁ k₀ k₁ h h'; rw [h.one h']
          | edge m =>
            intro r₀ r₁ k₀ k₁ h h'
            rcases List.mem_append.1 m with m | m
            · rw [(O.joined h h').2 (.edge m)]
            · rw [List.mem_singleton] at m
              cases m
              rw [h.one ua, h'.one ub, same]
          | symm _ ih => intro r₀ r₁ k₀ k₁ h h'; exact (ih h' h).symm
          | @trans _ c _ _ _ h1 h2 =>
            intro r₀ r₁ k₀ k₁ h h'
            obtain ⟨r, k, _, m⟩ := O.up c
            exact (h1 h m).trans (h2 m h')
        exact all j ux uy
  rw [Components.union]; dsimp only
  rw [fa, fb]
  split
  · rename_i e
    refine finish _ id (fun h => ?_) (fun h => .inl h) e
    obtain ⟨k, l, h⟩ := keep h
    exact ⟨k, by omega, h⟩
  · rename_i ne
    obtain ⟨_, _, ta⟩ := keep ua
    obtain ⟨_, _, tb⟩ := keep ub
    have go : ∀ small big, (small = ra ∧ big = rb) ∨ (small = rb ∧ big = ra) →
        Of (hang (find (find f.parent fuel a).1 fuel b).1 small big) (es ++ [(a, b)]) := by
      intro small big which
      refine finish _ (fun r => if r = small then big else r) (fun h => ?_) (fun {r r'} h => ?_) ?_
      · obtain ⟨k, l, h⟩ := keep h
        have : ∃ k' ≤ k + 1, _ := link (small := small) (big := big)
          (by rcases which with ⟨rfl, _⟩ | ⟨rfl, _⟩; exact ta.top; exact tb.top)
          (by rcases which with ⟨_, rfl⟩ | ⟨_, rfl⟩; exact tb.top; exact ta.top)
          (by rcases which with ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩; exact ne; exact Ne.symm ne) h
        obtain ⟨k', l', h⟩ := this
        exact ⟨k', by omega, h⟩
      · rcases which with ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ <;> split at h <;> split at h <;> omega
      · rcases which with ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ <;> simp
    split
    · exact go rb ra (.inr ⟨rfl, rfl⟩)
    · exact go ra rb (.inl ⟨rfl, rfl⟩)

theorem forest_of (es : List (Nat × Nat)) : Of (forest es).parent es := by
  have : ∀ (rest seen : List (Nat × Nat)) (f : Forest), Of f.parent seen →
      seen.length + rest.length ≤ es.length →
      Of (rest.foldl (union es.length) f).parent (seen ++ rest) := by
    intro rest
    induction rest with
    | nil => intro seen f O _; simpa using O
    | cons e rest ih =>
      intro seen f O h
      rw [List.length_cons] at h
      have next := O.union (fuel := es.length) (by omega) e
      have := ih (seen ++ [e]) _ next (by simp; omega)
      simpa using this
  refine this es [] alone ⟨fun x => ⟨x, 0, Nat.le_refl _, .root rfl⟩, ?_⟩ (by simp)
  have self : ∀ {x r k}, Up alone.parent x r k → x = r := fun h => (Up.root rfl).one h
  intro x y r r' k k' h h'
  rw [← self h, ← self h']
  refine ⟨fun e => e ▸ .refl _, fun j => ?_⟩
  induction j generalizing r r' k k' with
  | refl => rfl
  | edge m => cases m
  | @symm a b _ ih => exact (ih (.root rfl) (.root rfl)).symm
  | @trans a b c _ _ h1 h2 => exact (h1 (.root rfl) (.root rfl)).trans (h2 (.root rfl) (.root rfl))

theorem root_up (es : List (Nat × Nat)) (x : Nat) :
    ∃ k, Up (forest es).parent x (root es x) k := by
  obtain ⟨r, k, l, h⟩ := (forest_of es).up x
  exact ⟨k, by rw [root, (find_spec h l).1]; exact h⟩

/-- Two nodes have one root exactly when edges join them. -/
theorem root_iff (es : List (Nat × Nat)) (x y : Nat) : root es x = root es y ↔ Joined es x y := by
  obtain ⟨_, h⟩ := root_up es x
  obtain ⟨_, h'⟩ := root_up es y
  exact (forest_of es).joined h h'

theorem root_root (es : List (Nat × Nat)) (x : Nat) : root es (root es x) = root es x := by
  obtain ⟨_, h⟩ := root_up es x
  obtain ⟨_, h'⟩ := root_up es (root es x)
  exact h'.one (.root h.top)

/-- A component is named by the smallest of its nodes. -/
theorem named_by_the_smallest {nodes : List Nat} {es : List (Nat × Nat)} {x : Nat}
    (hx : x ∈ nodes) : name nodes es x ∈ nodes ∧ Joined es x (name nodes es x) ∧
      ∀ y ∈ nodes, Joined es x y → name nodes es x ≤ y := by
  have mem : ∀ y, y ∈ nodes.filter (fun y => root es y = root es x) ↔
      y ∈ nodes ∧ Joined es x y := by
    intro y
    rw [List.mem_filter, decide_eq_true_iff, eq_comm, root_iff]
  rw [name]
  cases h : (nodes.filter fun y => root es y = root es x).min? with
  | none =>
    rw [List.min?_eq_none_iff] at h
    have := (mem x).2 ⟨hx, .refl _⟩
    rw [h] at this
    cases this
  | some m =>
    have h := List.min?_eq_some_iff.1 h
    have := (mem m).1 h.1
    exact ⟨this.1, this.2, fun y hy j => h.2 y ((mem y).2 ⟨hy, j⟩)⟩

/-- Two nodes are given one component exactly when edges join them. -/
theorem one_component_iff_joined {nodes : List Nat} {es : List (Nat × Nat)} {x y : Nat}
    (hx : x ∈ nodes) (hy : y ∈ nodes) : name nodes es x = name nodes es y ↔ Joined es x y := by
  obtain ⟨mx, jx, sx⟩ := named_by_the_smallest (es := es) hx
  obtain ⟨my, jy, sy⟩ := named_by_the_smallest (es := es) hy
  constructor
  · intro e
    exact jx.trans (e ▸ jy.symm)
  · intro j
    exact Nat.le_antisymm (sx _ my (j.trans jy)) (sy _ mx (j.symm.trans jx))

/-- Every node is answered once, in ascending order. -/
theorem every_node_once {nodes : List Nat} (hn : nodes.Nodup) (es : List (Nat × Nat)) :
    ((components nodes es).1.map (·.1)).Perm nodes ∧
      (components nodes es).1.Pairwise fun a b => a.1 < b.1 := by
  have p := List.mergeSort_perm nodes fun a b => decide (a ≤ b)
  refine ⟨by simpa [components, List.map_map, Function.comp_def] using p, ?_⟩
  rw [components, List.pairwise_map]
  have le := List.pairwise_mergeSort (le := fun a b : Nat => decide (a ≤ b))
    (by simp; omega) (by simp; omega) nodes
  refine (le.and (p.nodup_iff.2 hn)).imp fun {a b} h => ?_
  have := of_decide_eq_true h.1
  have := h.2
  omega

theorem Joined.stays {nodes : List Nat} {es : List (Nat × Nat)}
    (closed : ∀ e ∈ es, e.1 ∈ nodes ∧ e.2 ∈ nodes) {a b : Nat} (h : Joined es a b) :
    a ∈ nodes ↔ b ∈ nodes := by
  induction h with
  | refl => exact .rfl
  | edge h => exact ⟨fun _ => (closed _ h).2, fun _ => (closed _ h).1⟩
  | symm _ ih => exact ih.symm
  | trans _ _ h1 h2 => exact h1.trans h2

/-- The count is of the components: of the nodes that name one. -/
theorem the_count_is_of_components {nodes : List Nat} (hn : nodes.Nodup) {es : List (Nat × Nat)}
    (closed : ∀ e ∈ es, e.1 ∈ nodes ∧ e.2 ∈ nodes) :
    (components nodes es).2 = (nodes.filter fun x => name nodes es x = x).length := by
  have p : ((nodes.filter fun x => root es x = x).map (name nodes es)).Perm
      (nodes.filter fun x => name nodes es x = x) := by
    refine (List.perm_ext_iff_of_nodup ?_ (hn.filter _)).2 fun a => ?_
    · refine List.pairwise_map.2 ((hn.filter _).imp_of_mem fun {a b} ha hb ne e => ne ?_)
      simp only [List.mem_filter, decide_eq_true_iff] at ha hb
      have := (root_iff es a b).2 ((one_component_iff_joined ha.1 hb.1).1 e)
      rw [ha.2, hb.2] at this
      exact this
    · simp only [List.mem_map, List.mem_filter, decide_eq_true_iff]
      constructor
      · rintro ⟨x, ⟨hx, _⟩, rfl⟩
        obtain ⟨m, j, _⟩ := named_by_the_smallest (es := es) hx
        exact ⟨m, ((one_component_iff_joined hx m).2 j).symm⟩
      · rintro ⟨ha, e⟩
        have j : Joined es a (root es a) := (root_iff ..).1 (root_root es a).symm
        have hr := (j.stays closed).1 ha
        exact ⟨root es a, ⟨hr, root_root es a⟩, by
          rw [← (one_component_iff_joined ha hr).2 j, e]⟩
  have := p.length_eq
  rw [List.length_map] at this
  exact this

end Drsg.Components
