import Drsg.Order

/-!
The projection tail: `row_tuples`, `grouped_tuples` and `execute_table` in
`crates/dr-strange-core/src/compute/exec.rs`, what a Cypher `RETURN` with
`DISTINCT`, aggregates, `ORDER BY`, `SKIP` and `LIMIT` answers.

The claims: `DISTINCT` keeps a tuple exactly where no earlier one equals it
(`distinct_snoc`); each distinct key gets one group holding every row with that
key, in row order (`group_eq`); each aggregate folds what its definition says
(`fold_count`, `fold_collect`, `fold_best`, `fold_distinct`); `DISTINCT` beside
an aggregate has nothing left to do, which is why `grouped_tuples` ignores it
(`grouped_distinct`); `ORDER BY` puts the tuples in order, loses none, and
leaves those its keys tie as they were (`sort_ordered`, `sort_perm`,
`sort_stable`); and pages by `SKIP` and `LIMIT` neither overlap nor skip a row
(`pages_join`). `sum` is `Sum.lean`'s; `avg` is not modelled, being a float.
-/

namespace Drsg.Tail

open Order (Val Vals Pre Tri cmp cmp_pre lex lex_pre)

/-- Induction on a list grown at its end, as rows arrive. -/
theorem snoc {P : List α → Prop} (nil : P []) (step : ∀ xs x, P xs → P (xs ++ [x])) :
    ∀ l, P l := by
  intro l
  rw [← l.reverse_reverse]
  induction l.reverse with
  | nil => exact nil
  | cons x xs ih => rw [List.reverse_cons]; exact step _ _ ih

/-- Two values a set holds as one. -/
def ties (c : α → α → Ordering) (x y : α) : Bool := c x y == .eq

theorem ties_iff {c : α → α → Ordering} {x y : α} : ties c x y = true ↔ c x y = .eq := by
  simp [ties]

/-- Ties are shared: what ties with one of two tied values ties with the other. -/
theorem ties_congr {c : α → α → Ordering} (h : Pre c) {x y : α} (e : ties c x y = true) (z : α) :
    ties c x z = ties c y z := by
  simp only [ties, (h.tri x y z).2 (ties_iff.1 e)]

theorem ties_comm {c : α → α → Ordering} (h : Pre c) (x y : α) : ties c x y = ties c y x := by
  simp only [ties, h.swap x y]; cases c x y <;> rfl

/-- One row of `DISTINCT`: kept unless something kept ties with it. -/
def keep (c : α → α → Ordering) (out : List α) (x : α) : List α :=
  if out.any (ties c x) then out else out ++ [x]

/-- `DISTINCT` over rows in order. -/
def distinct (c : α → α → Ordering) (xs : List α) : List α := xs.foldl (keep c) []

/-- A row ties with one kept exactly where it ties with one seen. -/
theorem any_distinct {c : α → α → Ordering} (h : Pre c) (x : α) :
    ∀ xs, (distinct c xs).any (ties c x) = xs.any (ties c x) := by
  apply snoc
  · rfl
  · intro xs y ih
    have : distinct c (xs ++ [y]) = keep c (distinct c xs) y := by simp [distinct]
    rw [this]
    unfold keep
    split
    · rename_i hy
      rw [ih, List.any_append]
      cases hxy : ties c x y
      · simp [hxy]
      · have : (distinct c xs).any (ties c x) = true := by
          rw [← hy]; congr 1; funext z; exact ties_congr h hxy z
        rw [ih] at this
        simp [this]
    · simp [ih]

/-- `DISTINCT` keeps a row exactly where no earlier row ties with it. -/
theorem distinct_snoc {c : α → α → Ordering} (h : Pre c) (xs : List α) (x : α) :
    distinct c (xs ++ [x]) =
      if xs.any (ties c x) then distinct c xs else distinct c xs ++ [x] := by
  have : distinct c (xs ++ [x]) = keep c (distinct c xs) x := by simp [distinct]
  rw [this, keep, any_distinct h]

/-- No two rows kept tie. -/
theorem distinct_apart {c : α → α → Ordering} (h : Pre c) :
    ∀ xs, (distinct c xs).Pairwise fun x y => ties c x y = false := by
  apply snoc
  · exact List.Pairwise.nil
  · intro xs x ih
    rw [distinct_snoc h]
    split
    · exact ih
    · rename_i hx
      rw [← any_distinct h] at hx
      refine List.pairwise_append.2 ⟨ih, List.pairwise_singleton _ _, ?_⟩
      intro y hy z hz
      obtain rfl := List.mem_singleton.1 hz
      have := List.any_eq_false.1 (Bool.eq_false_iff.2 hx) y hy
      rw [ties_comm h]; simpa using this

/-- Rows already apart are all kept. -/
theorem distinct_of_apart {c : α → α → Ordering} (h : Pre c) :
    ∀ xs, xs.Pairwise (fun x y => ties c x y = false) → distinct c xs = xs := by
  apply snoc
  · intro _; rfl
  · intro xs x ih hp
    obtain ⟨h1, _, h3⟩ := List.pairwise_append.1 hp
    rw [distinct_snoc h, ih h1]
    have : xs.any (ties c x) = false := List.any_eq_false.2 fun y hy => by
      rw [ties_comm h, h3 y hy x (List.mem_singleton.2 rfl)]; simp
    simp [this]

/-- One row into its group, or into a new one at the end: the map from key to
group in `grouped_tuples`. -/
def place (c : κ → κ → Ordering) (key : ρ → κ) (r : ρ) : List (κ × List ρ) → List (κ × List ρ)
  | [] => [(key r, [r])]
  | (k, rs) :: gs =>
    if ties c (key r) k then (k, rs ++ [r]) :: gs else (k, rs) :: place c key r gs

/-- The rows grouped by key, groups in the order their keys first appear. -/
def group (c : κ → κ → Ordering) (key : ρ → κ) (rows : List ρ) : List (κ × List ρ) :=
  rows.foldl (fun gs r => place c key r gs) []

theorem place_map {c : κ → κ → Ordering} (h : Pre c) (key : ρ → κ) (r : ρ) (f : κ → List ρ) :
    ∀ ks : List κ, ks.Pairwise (fun x y => ties c x y = false) →
    place c key r (ks.map fun k => (k, f k)) =
      if ks.any (ties c (key r)) then
        ks.map fun k => (k, f k ++ if ties c (key r) k then [r] else [])
      else ks.map (fun k => (k, f k)) ++ [(key r, [r])]
  | [], _ => rfl
  | k :: ks, hp => by
    obtain ⟨h1, h2⟩ := List.pairwise_cons.1 hp
    simp only [List.map_cons, place, List.any_cons]
    cases hk : ties c (key r) k
    · simp only [Bool.false_eq_true, ite_false, Bool.false_or, place_map h key r f ks h2,
        List.append_nil]
      split <;> rfl
    · simp only [ite_true, Bool.true_or, List.cons.injEq, true_and]
      apply List.map_congr_left
      intro k' hk'
      rw [ties_congr h hk, h1 k' hk']
      simp

/-- The groups are the distinct keys, each with every row whose key it is, in
row order. -/
theorem group_eq {c : κ → κ → Ordering} (h : Pre c) (key : ρ → κ) :
    ∀ rows, group c key rows =
      (distinct c (rows.map key)).map fun k => (k, rows.filter fun r => ties c (key r) k) := by
  apply snoc
  · rfl
  · intro rows r ih
    have : group c key (rows ++ [r]) = place c key r (group c key rows) := by simp [group]
    rw [this, ih, place_map h key r _ _ (distinct_apart h _), any_distinct h, List.map_append,
      List.map_singleton, distinct_snoc h]
    split
    · apply List.map_congr_left
      intro k _
      cases hk : ties c (key r) k <;> simp [List.filter_append, hk]
    · rename_i hr
      rw [List.map_append]
      congr 1
      · apply List.map_congr_left
        intro k hk
        have : ties c (key r) k = false := by
          rw [← any_distinct h] at hr
          simpa using List.any_eq_false.1 (Bool.eq_false_iff.2 hr) k hk
        simp [List.filter_append, this]
      · have none : rows.filter (fun x => ties c (key x) (key r)) = [] := by
          rw [List.filter_eq_nil_iff]
          intro x hx
          have := List.any_eq_false.1 (Bool.eq_false_iff.2 hr) (key x) (List.mem_map_of_mem hx)
          rw [ties_comm h]; exact this
        have self : ties c (key r) (key r) = true := ties_iff.2 (h.refl _)
        simp [List.filter_append, none, self]

/-- Every row is in one group: the groups hold as many rows as came in. -/
theorem group_keeps (c : κ → κ → Ordering) (key : ρ → κ) :
    ∀ rows, ((group c key rows).flatMap (·.2)).Perm rows := by
  have one : ∀ r gs, ((place c key r gs).flatMap (·.2)).Perm (gs.flatMap (·.2) ++ [r]) := by
    intro r gs
    induction gs with
    | nil => simp [place]
    | cons g gs ih =>
      obtain ⟨k, rs⟩ := g
      simp only [place]
      split
      · simp only [List.flatMap_cons, List.append_assoc]
        exact List.Perm.append_left _ List.perm_append_comm
      · simp only [List.flatMap_cons, List.append_assoc]
        exact List.Perm.append_left _ ih
  apply snoc
  · exact List.Perm.nil
  · intro rows r ih
    have : group c key (rows ++ [r]) = place c key r (group c key rows) := by simp [group]
    rw [this]
    exact (one r _).trans (ih.append_right _)

/-- An aggregate function over a group's values. -/
inductive Func
  | count
  | min
  | max
  | collect
  deriving DecidableEq, Repr

/-- A returned column: a group key, or an aggregate, `DISTINCT` or not, of an
argument or of `*`. -/
inductive Item
  | key
  | agg (f : Func) (distinct : Bool) (star : Bool)
  deriving DecidableEq, Repr

/-- An accumulator. -/
inductive Acc
  | count (n : Nat)
  | best (max : Bool) (b : Option Val)
  | collect (vs : List Val)

/-- `Acc::for_item`. -/
def Func.start : Func → Acc
  | .count => .count 0
  | .min => .best false none
  | .max => .best true none
  | .collect => .collect []

/-- The order `min` (`false`) or `max` (`true`) seeks the least of. -/
def dir (max : Bool) (a b : Val) : Ordering := if max then (cmp a b).swap else cmp a b

theorem dir_pre (max : Bool) : Pre (dir max) := by
  cases max
  · exact cmp_pre
  · exact cmp_pre.rev

/-- `v` in place of the best so far where it is strictly better. -/
def better (c : Val → Val → Ordering) (b : Option Val) (v : Val) : Option Val :=
  match b with
  | none => some v
  | some b => if c v b == .lt then some v else some b

/-- `Null`, which every aggregate but `count(*)` skips. -/
def isNull : Val → Bool
  | .null => true
  | _ => false

/-- `Acc::take` with a value. -/
def take (a : Acc) (v : Val) : Acc :=
  if isNull v then a else
  match a with
  | .count n => .count (n + 1)
  | .best m b => .best m (better (dir m) b v)
  | .collect vs => .collect (vs ++ [v])

/-- `Acc::take` on a `DISTINCT` aggregate: the values folded so far, and the fold. -/
def takeNew (s : List Val × Acc) (v : Val) : List Val × Acc :=
  if s.1.any (ties cmp v) then s else (s.1 ++ [v], take s.2 v)

/-- A list value's items. -/
def vals : List Val → Vals
  | [] => .nil
  | v :: vs => .cons v (vals vs)

/-- `Acc::finish`. -/
def finish : Acc → Val
  | .count n => .int n
  | .best _ b => b.getD .null
  | .collect vs => .list (vals vs)

/-- One aggregate column over its group's values. `count(*)` counts rows, and
has nothing to be distinct about. -/
def column (f : Func) (distinct star : Bool) (vs : List Val) : Val :=
  if star then (if f = .count then .int vs.length else finish f.start)
  else if distinct then finish (vs.foldl takeNew ([], f.start)).2
  else finish (vs.foldl take f.start)

/-- The values a fold does not skip. -/
def present (vs : List Val) : List Val := vs.filter fun v => !isNull v

/-- A fold is over the values that are there. -/
theorem fold_present (vs : List Val) (a : Acc) : vs.foldl take a = (present vs).foldl take a := by
  induction vs generalizing a with
  | nil => rfl
  | cons v vs ih =>
    rw [List.foldl_cons, ih]
    cases h : isNull v <;> simp [take, h, present]

/-- `count` is how many values are not null. -/
theorem fold_count (vs : List Val) : column .count false false vs = .int (present vs).length := by
  have : ∀ (ws : List Val) (n : Nat), (∀ w ∈ ws, isNull w = false) →
      ws.foldl take (.count n) = .count (n + ws.length) := by
    intro ws
    induction ws with
    | nil => intros; rfl
    | cons w ws ih =>
      intro n h
      have hw := h w List.mem_cons_self
      rw [List.foldl_cons, show take (.count n) w = .count (n + 1) by simp [take, hw],
        ih _ fun x hx => h x (List.mem_cons_of_mem _ hx), List.length_cons]
      congr 1; omega
  simp only [column, Bool.false_eq_true, ite_false, Func.start]
  rw [fold_present, this _ 0 (by simp [present])]
  simp [finish]

/-- `collect` is the values that are not null, in row order. -/
theorem fold_collect (vs : List Val) :
    column .collect false false vs = .list (vals (present vs)) := by
  have : ∀ (ws us : List Val), (∀ w ∈ ws, isNull w = false) →
      ws.foldl take (.collect us) = .collect (us ++ ws) := by
    intro ws
    induction ws with
    | nil => intro us _; simp
    | cons w ws ih =>
      intro us h
      have hw := h w List.mem_cons_self
      rw [List.foldl_cons, show take (.collect us) w = .collect (us ++ [w]) by simp [take, hw],
        ih _ fun x hx => h x (List.mem_cons_of_mem _ hx)]
      simp
  simp only [column, Bool.false_eq_true, ite_false, Func.start]
  rw [fold_present, this _ [] (by simp [present])]
  rfl

/-- `b` is the first of the best of `vs`: better than all before it, and at
least as good as all after. -/
def FirstBest (c : Val → Val → Ordering) (vs : List Val) (b : Val) : Prop :=
  ∃ pre post, vs = pre ++ b :: post ∧ (∀ v ∈ pre, c b v = .lt) ∧ ∀ v ∈ post, c b v ≠ .gt

/-- `min` is the least value that is not null, `max` the greatest, the first
where several tie, and `Null` where there is none. -/
theorem fold_best (m : Bool) (vs : List Val) :
    match vs.foldl take (.best m none) with
    | .best m' none => m' = m ∧ present vs = []
    | .best m' (some b) => m' = m ∧ FirstBest (dir m) (present vs) b
    | _ => False := by
  have hp := dir_pre m
  rw [fold_present]
  have : ∀ v ∈ present vs, isNull v = false := by simp [present]
  revert this
  generalize present vs = ws
  revert ws
  apply snoc
  · simp
  · intro ws w ih h
    have ih := ih fun x hx => h x (List.mem_append_left _ hx)
    have hw := h w (List.mem_append_right _ (List.mem_singleton.2 rfl))
    rw [List.foldl_append, List.foldl_cons, List.foldl_nil]
    revert ih
    cases ws.foldl take (.best m none) with
    | count _ => exact False.elim
    | collect _ => exact False.elim
    | best m' b =>
      cases b with
      | none =>
        rintro ⟨rfl, rfl⟩
        simp only [take, hw, Bool.false_eq_true, ite_false, better]
        exact ⟨trivial, [], [], rfl, by simp, by simp⟩
      | some b =>
        rintro ⟨rfl, pre, post, rfl, h1, h2⟩
        simp only [take, hw, Bool.false_eq_true, ite_false, better]
        by_cases hlt : dir m' w b = .lt
        · simp only [hlt, beq_self_eq_true, ite_true]
          refine ⟨trivial, pre ++ b :: post, [], by simp, ?_, by simp⟩
          intro v hv
          have : dir m' b v ≠ .gt := by
            rcases List.mem_append.1 hv with hv | hv
            · simp [h1 v hv]
            · rcases List.mem_cons.1 hv with rfl | hv
              · simp [hp.refl]
              · exact h2 v hv
          exact (hp.tri w b v).1 hlt this
        · have : (dir m' w b == .lt) = false := by simpa using hlt
          simp only [this, Bool.false_eq_true, ite_false]
          refine ⟨trivial, pre, post ++ [w], by simp, h1, ?_⟩
          intro v hv
          rcases List.mem_append.1 hv with hv | hv
          · exact h2 v hv
          · obtain rfl := List.mem_singleton.1 hv
            rw [hp.swap v b]
            cases e : dir m' v b <;> simp_all

/-- A `DISTINCT` aggregate is the plain one over the distinct values. -/
theorem fold_distinct (f : Func) (vs : List Val) :
    column f true false vs = column f false false (distinct cmp vs) := by
  have : ∀ vs, vs.foldl takeNew ([], f.start) =
      (distinct cmp vs, (distinct cmp vs).foldl take f.start) := by
    apply snoc
    · rfl
    · intro vs v ih
      rw [List.foldl_append, ih, List.foldl_cons, List.foldl_nil, takeNew,
        show distinct cmp (vs ++ [v]) = keep cmp (distinct cmp vs) v by simp [distinct], keep]
      split <;> simp
  simp [column, this]

/-- A row's values, one per item; `count(*)` reads none, and its cell is unused. -/
abbrev Row := List Val

/-- A row's group key: its cells under key items. -/
def keyOf : List Item → Row → List Val
  | .key :: is, v :: r => v :: keyOf is r
  | .agg .. :: is, _ :: r => keyOf is r
  | _, _ => []

/-- One group's tuple: its key's values and its aggregates in query order. -/
def tuple : List Item → Nat → List Val → List Row → List Val
  | [], _, _, _ => []
  | .key :: is, i, k, rs => k.headD .null :: tuple is (i + 1) k.tail rs
  | .agg f d s :: is, i, k, rs =>
    column f d s (rs.map fun r => r.getD i .null) :: tuple is (i + 1) k rs

/-- Some item is an aggregate. -/
def aggregates (is : List Item) : Bool := is.any (· ≠ .key)

/-- `grouped_tuples`: no rows and no key is still one group. -/
def grouped (is : List Item) (rows : List Row) : List (List Val) :=
  match group (lex cmp) (keyOf is) rows with
  | [] => if is.all (· ≠ .key) then [tuple is 0 [] []] else []
  | gs => gs.map fun g => tuple is 0 g.1 g.2

/-- Tuples of tied groups are of tied keys. -/
theorem tuple_ties (is : List Item) : ∀ (i : Nat) (k k' : List Val) (rs rs' : List Row),
    k.length = is.count .key → k'.length = is.count .key →
    lex cmp (tuple is i k rs) (tuple is i k' rs') = .eq → lex cmp k k' = .eq := by
  induction is with
  | nil =>
    intro i k k' rs rs' h h' _
    obtain rfl := List.eq_nil_of_length_eq_zero h
    obtain rfl := List.eq_nil_of_length_eq_zero h'
    rfl
  | cons it is ih =>
    intro i k k' rs rs' h h' e
    cases it with
    | key =>
      cases k with
      | nil => simp at h
      | cons v k =>
        cases k' with
        | nil => simp at h'
        | cons v' k' =>
          simp only [tuple, List.headD_cons, List.tail_cons, lex] at e ⊢
          simp only [List.length_cons, List.count_cons_self, Nat.add_right_cancel_iff] at h h'
          cases hv : cmp v v' <;> rw [hv] at e <;> simp [Ordering.then] at e
          simp [Ordering.then, ih _ k k' rs rs' h h' e]
    | agg f d s =>
      have hc : (Item.agg f d s :: is).count .key = is.count .key := by simp
      rw [hc] at h h'
      simp only [tuple, lex] at e
      generalize column f d s _ = x at e
      generalize column f d s _ = y at e
      cases hx : cmp x y <;> rw [hx] at e <;> simp [Ordering.then] at e
      exact ih _ k k' rs rs' h h' e

theorem keyOf_length (is : List Item) : ∀ r : Row, r.length = is.length →
    (keyOf is r).length = is.count .key := by
  induction is with
  | nil => intro r h; cases r <;> simp_all [keyOf]
  | cons it is ih =>
    intro r h
    cases r with
    | nil => simp at h
    | cons v r =>
      have := ih r (by simpa using h)
      cases it <;> simp [keyOf, this]

/-- What `DISTINCT` keeps was among the rows. -/
theorem distinct_mem {c : α → α → Ordering} (h : Pre c) : ∀ xs, ∀ x ∈ distinct c xs, x ∈ xs := by
  apply snoc
  · exact fun _ h => h
  · intro xs y ih x hx
    rw [distinct_snoc h] at hx
    split at hx
    · exact List.mem_append_left _ (ih x hx)
    · rcases List.mem_append.1 hx with hx | hx
      · exact List.mem_append_left _ (ih x hx)
      · exact List.mem_append_right _ hx

/-- No two groups' tuples tie, so `RETURN DISTINCT` beside an aggregate drops
nothing. -/
theorem grouped_distinct (is : List Item) (rows : List Row)
    (h : ∀ r ∈ rows, r.length = is.length) :
    distinct (lex cmp) (grouped is rows) = grouped is rows := by
  have hp := lex_pre cmp_pre
  apply distinct_of_apart hp
  unfold grouped
  split
  · split <;> simp
  · rw [group_eq hp, List.map_map]
    refine List.pairwise_map.2 ((distinct_apart hp _).imp_of_mem ?_)
    intro k k' hk hk' hne
    have len : ∀ k ∈ distinct (lex cmp) (rows.map (keyOf is)), k.length = is.count .key := by
      intro k hk
      obtain ⟨r, hr, rfl⟩ := List.mem_map.1 (distinct_mem hp _ k hk)
      exact keyOf_length is r (h r hr)
    rw [← Bool.not_eq_true, ties_iff] at hne ⊢
    exact fun e => hne (tuple_ties is 0 k k' _ _ (len k hk) (len k' hk') e)

/-- An `ORDER BY` key: a column, and whether it descends. -/
structure Key where
  col : Nat
  desc : Bool
  deriving Repr

/-- `cmp_columns`: a column a tuple has not got reads as `Null`. -/
def cmpCols : List Key → List Val → List Val → Ordering
  | [], _, _ => .eq
  | k :: ks, a, b =>
    (dir k.desc (a.getD k.col .null) (b.getD k.col .null)).then (cmpCols ks a b)

theorem cmpCols_pre : ∀ ks, Pre (cmpCols ks)
  | [] => ⟨fun _ _ => rfl, fun _ _ _ => by simp [Tri, cmpCols]⟩
  | k :: ks => ((dir_pre k.desc).on fun a : List Val => a.getD k.col .null).andThen (cmpCols_pre ks)

/-- One tuple may stand before another. -/
def le (ks : List Key) (a b : List Val) : Bool := cmpCols ks a b != .gt

/-- `ORDER BY`: a stable sort. -/
def sort (ks : List Key) (ts : List (List Val)) : List (List Val) := ts.mergeSort (le ks)

theorem le_trans (ks : List Key) (a b c : List Val) (h : le ks a b) (h' : le ks b c) :
    le ks a c := by
  have hp := cmpCols_pre ks
  simp only [le, bne_iff_ne, ne_eq] at *
  cases e : cmpCols ks a b with
  | lt => simp [(hp.tri a b c).1 e h']
  | eq => rw [(hp.tri a b c).2 e]; exact h'
  | gt => exact absurd e h

theorem le_total (ks : List Key) (a b : List Val) : le ks a b || le ks b a := by
  simp only [le, (cmpCols_pre ks).swap a b]
  cases cmpCols ks a b <;> rfl

/-- Sorted tuples are in the order asked for. -/
theorem sort_ordered (ks : List Key) (ts : List (List Val)) : (sort ks ts).Pairwise fun a b => le ks a b :=
  List.pairwise_mergeSort (le_trans ks) (le_total ks) ts

/-- They are the same tuples. -/
theorem sort_perm (ks : List Key) (ts : List (List Val)) : (sort ks ts).Perm ts :=
  List.mergeSort_perm ts (le ks)

/-- Tuples already in order among themselves, those the keys tie above all, stay
in it. -/
theorem sort_stable (ks : List Key) (ts us : List (List Val)) (h : us.Pairwise fun a b => le ks a b)
    (hs : us.Sublist ts) : us.Sublist (sort ks ts) :=
  List.sublist_mergeSort (le_trans ks) (le_total ks) h hs

/-- `SKIP` and `LIMIT`. -/
def page (skip : Nat) (limit : Option Nat) (ts : List α) : List α :=
  match limit with
  | none => ts.drop skip
  | some n => (ts.drop skip).take n

/-- A page and the one after it are the page of both. -/
theorem pages_join (ts : List α) (s n m : Nat) :
    page s (some n) ts ++ page (s + n) (some m) ts = page s (some (n + m)) ts := by
  simp only [page, ← List.drop_drop]
  rw [List.take_add]

/-- A page and the rest after it are the rest. -/
theorem page_rest (ts : List α) (s n : Nat) :
    page s (some n) ts ++ page (s + n) none ts = page s none ts := by
  simp only [page, ← List.drop_drop, List.take_append_drop]

/-- `execute_table` over the rows' values. -/
def table (is : List Item) (dis : Bool) (ks : List Key) (skip : Nat) (limit : Option Nat)
    (rows : List Row) : List (List Val) :=
  page skip limit (sort ks (if aggregates is then grouped is rows
    else if dis then distinct (lex cmp) rows else rows))

end Drsg.Tail
