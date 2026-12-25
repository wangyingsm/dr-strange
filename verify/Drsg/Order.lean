import Drsg.Compare

/-!
The canonical order over property values: `total_cmp` in
`crates/dr-strange-core/src/compute/expr.rs`, which `DISTINCT`, grouping,
`ORDER BY`, `min` and `max` compare by, and `partial_cmp` beside it, which a
filter compares by.

A value is flattened to a list of integers, its type first, and two values
compare as those lists do, then, for lists and maps, element by element. The
claims: this is a total preorder at any nesting (`cmp_pre`), which a sort and an
ordered set need; an integer stands against a float where `cmp_int_float` puts
it (`int_float`); and wherever a filter can compare two values, it finds what
the order does (`filter_agrees`), so `DISTINCT` never parts what `=` calls
equal. Before the fix floats followed IEEE `totalOrder`, which puts `-0.0` below
`0.0` (`total_order_parts_the_zeros`).
-/

namespace Drsg.Order

open Compare (F cmpI ct)

/-- What transitivity asks of three comparisons, `a` with `b`, `b` with `c` and
`a` with `c`: below goes through a tie or below, and a tie changes nothing. -/
def Tri (ab bc ac : Ordering) : Prop := (ab = .lt → bc ≠ .gt → ac = .lt) ∧ (ab = .eq → ac = bc)

/-- A comparison that is a total preorder. -/
structure Pre (c : α → α → Ordering) : Prop where
  /-- Compared the other way round, the answer is turned round. -/
  swap : ∀ x y, c y x = (c x y).swap
  /-- It is transitive. -/
  tri : ∀ x y z, Tri (c x y) (c y z) (c x z)

/-- A tie-break keeps transitivity, and matters only where both comparisons tie. -/
theorem Tri.then {ab bc ac ab' bc' ac' : Ordering} (h : Tri ab bc ac)
    (h' : ab = .eq → bc = .eq → Tri ab' bc' ac') :
    Tri (ab.then ab') (bc.then bc') (ac.then ac') := by
  obtain ⟨h1, h2⟩ := h
  cases ab
  · cases bc <;> simp_all [Tri, Ordering.then]
  · obtain rfl := h2 rfl
    cases ac
    · simp_all [Tri, Ordering.then]
    · simpa [Ordering.then] using h' rfl rfl
    · simp_all [Tri, Ordering.then]
  · simp [Tri, Ordering.then]

theorem swap_then (a b : Ordering) : (a.then b).swap = a.swap.then b.swap := by
  cases a <;> rfl

theorem Pre.refl {c : α → α → Ordering} (h : Pre c) (x : α) : c x x = .eq := by
  have := h.swap x x
  cases hx : c x x <;> simp_all

theorem Pre.symm {c : α → α → Ordering} (h : Pre c) {x y : α} (e : c x y = .eq) :
    c y x = .eq := by rw [h.swap, e]; rfl

theorem Pre.trans {c : α → α → Ordering} (h : Pre c) {x y z : α} (e : c x y = .eq)
    (e' : c y z = .eq) : c x z = .eq := by rw [(h.tri x y z).2 e, e']

/-- Integers are in order. -/
theorem cmpI_pre : Pre cmpI where
  swap x y := by
    unfold cmpI
    split <;> split <;> (repeat' split) <;> first | rfl | (exfalso; omega)
  tri x y z := by
    constructor
    · intro h h'
      rw [Compare.cmpI_lt] at h ⊢
      rw [Ne, Compare.cmpI_gt] at h'
      omega
    · intro h; rw [Compare.cmpI_eq] at h; rw [h]

/-- A preorder on what `f` reads of a value. -/
theorem Pre.on {c : β → β → Ordering} (h : Pre c) (f : α → β) : Pre fun x y => c (f x) (f y) :=
  ⟨fun x y => h.swap (f x) (f y), fun x y z => h.tri (f x) (f y) (f z)⟩

/-- One preorder, then another where it ties. -/
theorem Pre.andThen {c d : α → α → Ordering} (h : Pre c) (h' : Pre d) :
    Pre fun x y => (c x y).then (d x y) where
  swap x y := by simp only [swap_then, h.swap x y, h'.swap x y]
  tri x y z := (h.tri x y z).then fun _ _ => h'.tri x y z

/-- A preorder descending. -/
theorem Pre.rev {c : α → α → Ordering} (h : Pre c) : Pre fun x y => (c x y).swap where
  swap x y := by simp only [h.swap x y]
  tri x y z := by
    simp only [← h.swap]
    constructor
    · intro hyx hzy
      cases e : c z y with
      | lt => exact (h.tri z y x).1 e (by simp [hyx])
      | eq => rw [(h.tri z y x).2 e, hyx]
      | gt => exact absurd e hzy
    · intro hyx
      rw [h.swap x z, h.swap y z, (h.tri x y z).2 (h.symm hyx)]

/-- Lists element by element, then by length: `zip`, then the lengths. -/
def lex (c : α → α → Ordering) : List α → List α → Ordering
  | [], [] => .eq
  | [], _ :: _ => .lt
  | _ :: _, [] => .gt
  | x :: xs, y :: ys => (c x y).then (lex c xs ys)

/-- Lists of values in a preorder are in one. -/
theorem lex_pre {c : α → α → Ordering} (h : Pre c) : Pre (lex c) where
  swap x := by
    induction x with
    | nil => intro y; cases y <;> rfl
    | cons a x ih =>
      intro y
      cases y with
      | nil => rfl
      | cons b y => simp only [lex, swap_then, h.swap a b, ih y]
  tri x := by
    induction x with
    | nil => intro y z; cases y <;> cases z <;> simp [Tri, lex]
    | cons a x ih =>
      intro y z
      cases y with
      | nil => cases z <;> simp [Tri, lex]
      | cons b y =>
        cases z with
        | nil => simp only [Tri, lex]; constructor <;> intro h <;> simp_all
        | cons d z => exact (h.tri a b d).then fun _ _ => ih y z

mutual
/-- A property value. Text is its UTF-8 bytes. -/
inductive Val
  | null
  | bool (b : Bool)
  | int (i : Int)
  | float (f : F)
  | str (s : List Nat)
  | bytes (s : List Nat)
  | vector (fs : List F)
  | list (vs : Vals)
  | map (es : Entries)
/-- The items of a list. -/
inductive Vals
  | nil
  | cons (v : Val) (vs : Vals)
/-- The entries of a map in key order: key, value, description. -/
inductive Entries
  | nil
  | cons (k : List Nat) (v : Val) (d : Option (List Nat)) (es : Entries)
end

/-- A finite float over the least exponent an `f64` has, `2⁻¹⁰⁷⁴`: an integer. -/
def scaled (m e : Int) : Int := m * 2 ^ (e + (1074 : Nat)).toNat

/-- A float on the number line: `-∞`, the finite values, `+∞`, then every NaN;
a zero of either sign is `0`. -/
def line : F → List Int
  | .inf true => [0, 0]
  | .zero _ => [1, 0]
  | .fin m e => [1, scaled m e]
  | .inf false => [2, 0]
  | .nan _ => [3, 0]

/-- An integer on the same line. -/
def lineI (x : Int) : List Int := [1, x * 2 ^ 1074]

/-- `type_rank`. -/
def rank : Val → Int
  | .null => 0
  | .bool _ => 1
  | .int _ | .float _ => 2
  | .str _ => 3
  | .bytes _ => 4
  | .vector _ => 5
  | .list _ => 6
  | .map _ => 7

/-- What a value holds beside its type, a list's and a map's items aside. -/
def body : Val → List Int
  | .bool b => [if b then 1 else 0]
  | .int i => lineI i
  | .float f => line f
  | .str s | .bytes s => s.map Int.ofNat
  | .vector fs => fs.flatMap line
  | _ => []

/-- A description, absent before any present. -/
def descr : Option (List Nat) → List Int
  | none => []
  | some s => 1 :: s.map Int.ofNat

/-- A value flattened: its type, then what it holds. -/
def flat (v : Val) : List Int := rank v :: body v

mutual
/-- `total_cmp`. -/
def cmp (a b : Val) : Ordering := (lex cmpI (flat a) (flat b)).then (inner a b)
/-- The items of two lists, or of two maps. -/
def inner : Val → Val → Ordering
  | .list xs, .list ys => cmps xs ys
  | .map xs, .map ys => cmpe xs ys
  | _, _ => .eq
/-- Two lists' items. -/
def cmps : Vals → Vals → Ordering
  | .nil, .nil => .eq
  | .nil, .cons .. => .lt
  | .cons .., .nil => .gt
  | .cons x xs, .cons y ys =>
    ((lex cmpI (flat x) (flat y)).then (inner x y)).then (cmps xs ys)
/-- Two maps' entries. -/
def cmpe : Entries → Entries → Ordering
  | .nil, .nil => .eq
  | .nil, .cons .. => .lt
  | .cons .., .nil => .gt
  | .cons k v d es, .cons k' v' d' es' =>
    ((lex cmpI (k.map Int.ofNat) (k'.map Int.ofNat)).then
      (((lex cmpI (flat v) (flat v')).then (inner v v')).then
        (lex cmpI (descr d) (descr d')))).then (cmpe es es')
end

theorem flat_pre : Pre fun a b => lex cmpI (flat a) (flat b) := (lex_pre cmpI_pre).on flat

/-- Values whose flat forms tie are of one type. -/
theorem flat_rank {a b : Val} (h : lex cmpI (flat a) (flat b) = .eq) : rank a = rank b := by
  simp only [flat, lex] at h
  cases hc : cmpI (rank a) (rank b) <;> rw [hc] at h <;> simp [Ordering.then] at h
  exact (Compare.cmpI_eq _ _).1 hc

mutual
theorem inner_swap : ∀ a b, inner b a = (inner a b).swap
  | .list xs, b => by cases b <;> simp only [inner, Ordering.swap_eq]; exact cmps_swap xs _
  | .map xs, b => by cases b <;> simp only [inner, Ordering.swap_eq]; exact cmpe_swap xs _
  | .null, b | .bool _, b | .int _, b | .float _, b | .str _, b | .bytes _, b | .vector _, b => by
    cases b <;> rfl
theorem cmps_swap : ∀ xs ys, cmps ys xs = (cmps xs ys).swap
  | .nil, ys => by cases ys <;> rfl
  | .cons x xs, .nil => rfl
  | .cons x xs, .cons y ys => by
    simp only [cmps, swap_then, inner_swap x y, cmps_swap xs ys, flat_pre.swap x y]
theorem cmpe_swap : ∀ xs ys, cmpe ys xs = (cmpe xs ys).swap
  | .nil, ys => by cases ys <;> rfl
  | .cons .., .nil => rfl
  | .cons k v d es, .cons k' v' d' es' => by
    simp only [cmpe, swap_then, inner_swap v v', cmpe_swap es es', flat_pre.swap v v',
      (lex_pre cmpI_pre).swap (k.map Int.ofNat) (k'.map Int.ofNat),
      (lex_pre cmpI_pre).swap (descr d) (descr d')]
end

mutual
theorem inner_tri : ∀ a b c, rank a = rank b → rank b = rank c →
    Tri (inner a b) (inner b c) (inner a c)
  | .list xs, b, c => by
    intro h h'
    cases b <;> simp [rank] at h
    cases c <;> simp [rank] at h'
    exact cmps_tri xs _ _
  | .map xs, b, c => by
    intro h h'
    cases b <;> simp [rank] at h
    cases c <;> simp [rank] at h'
    exact cmpe_tri xs _ _
  | .null, b, c | .bool _, b, c | .int _, b, c | .float _, b, c | .str _, b, c
  | .bytes _, b, c | .vector _, b, c => by
    intro h h'
    cases b <;> simp [rank] at h <;> simp [Tri, inner]
theorem cmps_tri : ∀ xs ys zs, Tri (cmps xs ys) (cmps ys zs) (cmps xs zs)
  | .nil, ys, zs => by cases ys <;> cases zs <;> simp [Tri, cmps]
  | .cons x xs, .nil, zs => by cases zs <;> simp [Tri, cmps]
  | .cons x xs, .cons y ys, .nil => by
    simp only [Tri, cmps]; constructor <;> intro h <;> simp_all
  | .cons x xs, .cons y ys, .cons z zs => by
    simp only [cmps]
    exact ((flat_pre.tri x y z).then fun h h' =>
      inner_tri x y z (flat_rank h) (flat_rank h')).then fun _ _ => cmps_tri xs ys zs
theorem cmpe_tri : ∀ xs ys zs, Tri (cmpe xs ys) (cmpe ys zs) (cmpe xs zs)
  | .nil, ys, zs => by cases ys <;> cases zs <;> simp [Tri, cmpe]
  | .cons .., .nil, zs => by cases zs <;> simp [Tri, cmpe]
  | .cons .., .cons .., .nil => by
    simp only [Tri, cmpe]; constructor <;> intro h <;> simp_all
  | .cons k v d es, .cons k' v' d' es', .cons k'' v'' d'' es'' => by
    simp only [cmpe]
    exact (((lex_pre cmpI_pre).tri _ _ _).then fun _ _ =>
      ((flat_pre.tri v v' v'').then fun h h' =>
        inner_tri v v' v'' (flat_rank h) (flat_rank h')).then fun _ _ =>
          (lex_pre cmpI_pre).tri _ _ _).then fun _ _ => cmpe_tri es es' es''
end

/-- `total_cmp` is a total preorder, over every value and at any nesting. -/
theorem cmp_pre : Pre cmp where
  swap a b := by simp only [cmp, swap_then, inner_swap a b, flat_pre.swap a b]
  tri a b c := by
    simp only [cmp]
    exact (flat_pre.tri a b c).then fun h h' => inner_tri a b c (flat_rank h) (flat_rank h')

/-- Scaling both sides by a power of two changes no comparison. -/
theorem cmpI_scale (a b : Int) (n : Nat) : cmpI (a * 2 ^ n) (b * 2 ^ n) = cmpI a b := by
  have hp : (0 : Int) < 2 ^ n := Int.pow_pos (by decide)
  have h1 : a * 2 ^ n < b * 2 ^ n ↔ a < b := Int.mul_lt_mul_right hp
  have h2 : a * 2 ^ n = b * 2 ^ n ↔ a = b :=
    ⟨Int.eq_of_mul_eq_mul_right (Int.ne_of_gt hp), fun h => by rw [h]⟩
  simp only [cmpI, h1, h2]

/-- An integer against a finite float over any least exponent `-k`. -/
theorem scale_fin (x m e : Int) (k : Nat) (h : -(k : Int) ≤ e) :
    cmpI (x * 2 ^ k) (m * 2 ^ (e + k).toNat) = ct x (.fin m e) := by
  simp only [ct]
  split
  · have : (e + k).toNat = e.toNat + k := by omega
    rw [this, Int.pow_add, ← Int.mul_assoc, cmpI_scale]
  · have : k = (-e).toNat + (e + k).toNat := by omega
    conv => lhs; arg 1; rw [this, Int.pow_add, ← Int.mul_assoc]
    rw [cmpI_scale]

/-- The exponent of a decoded `f64` is at least `-1074`. -/
def Real : F → Prop
  | .fin _ e => -1074 ≤ e
  | _ => True

theorem decode_real (b : Nat) : Real (Compare.decode b) := by
  unfold Compare.decode
  simp only
  repeat' split
  all_goals simp only [Real]
  all_goals omega

/-- An integer ties with, precedes or follows a float exactly as `cmp_int_float`
answers. -/
theorem int_float (r : Compare.Rounding) (x : Int) (f : F) (lo : -2 ^ 63 ≤ x) (hi : x < 2 ^ 63)
    (h : Real f) : cmp (.int x) (.float f) = Compare.cmpIntFloat r x f := by
  rw [Compare.cmp_exact r x f lo hi]
  have hx (k : Nat) : cmpI (x * 2 ^ k) 0 = cmpI x 0 := by
    have := cmpI_scale x 0 k
    rwa [Int.zero_mul] at this
  have two : cmpI 2 2 = .eq := by decide
  have one : cmpI 1 1 = .eq := by decide
  cases f with
  | nan n => simp only [cmp, flat, rank, body, lineI, line, lex, two, inner, ct]; rfl
  | inf n => cases n <;> simp only [cmp, flat, rank, body, lineI, line, lex, two, inner, ct] <;> rfl
  | zero n =>
    simp only [cmp, flat, rank, body, lineI, line, lex, two, one, inner, ct, hx, Ordering.then]
    cases cmpI x 0 <;> rfl
  | fin m e =>
    have := scale_fin x m e 1074 h
    simp only [cmp, flat, rank, body, lineI, line, scaled, lex, two, one, inner, Ordering.then, this]
    cases ct x (.fin m e) <;> rfl

/-- A value no filter can place: a NaN. -/
def isNan : Val → Bool
  | .float (.nan _) => true
  | _ => false

/-- `partial_cmp`: booleans, strings, and numbers other than a NaN. -/
def filter (a b : Val) : Option Ordering :=
  if isNan a || isNan b then none else
  match a, b with
  | .bool _, .bool _ | .str _, .str _ | .int _, .int _ | .int _, .float _ | .float _, .int _
  | .float _, .float _ => some (cmp a b)
  | _, _ => none

/-- Wherever a filter can compare two values, the order answers the same: what
`=` calls equal, `DISTINCT` and grouping hold as one. -/
theorem filter_agrees (a b : Val) (o : Ordering) (h : filter a b = some o) : cmp a b = o := by
  unfold filter at h
  split at h
  · cases h
  · split at h <;> simp_all

/-- Every NaN is one value, and every other number precedes it. -/
theorem nan_last (n n' : Bool) (f : F) : cmp (.float (.nan n)) (.float (.nan n')) = .eq ∧
    (isNan (.float f) = false → cmp (.float f) (.float (.nan n)) = .lt) := by
  refine ⟨by cases n <;> cases n' <;> decide, ?_⟩
  have two : cmpI 2 2 = .eq := by decide
  cases f with
  | nan _ => simp [isNan]
  | inf s => intro _; cases s <;> cases n <;> decide
  | zero s => intro _; cases s <;> cases n <;> decide
  | fin m e =>
    intro _
    simp [cmp, flat, rank, body, line, lex, two, inner]
    rfl

/-- A float in IEEE `totalOrder`, as the order placed it before the fix: a zero
and a NaN each by sign. -/
def ieee : F → List Int
  | .nan true => [0, 0]
  | .inf true => [1, 0]
  | .zero true => [2, 0, 0]
  | .zero false => [2, 0, 1]
  | .fin m e => [2, scaled m e, 0]
  | .inf false => [3, 0]
  | .nan false => [4, 0]

/-- Why it was replaced: it parted the two zeros a filter calls equal, and put a
negative NaN before every number. -/
theorem total_order_parts_the_zeros :
    lex cmpI (ieee (.zero true)) (ieee (.zero false)) = .lt ∧
    filter (.float (.zero true)) (.float (.zero false)) = some .eq ∧
    lex cmpI (ieee (.nan true)) (ieee (.inf true)) = .lt := by decide

end Drsg.Order
