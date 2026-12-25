/-!
Integer arithmetic and `sum` in the query engine: `arith` in
`crates/dr-strange-core/src/compute/expr.rs` and the `Sum` accumulator in
`compute/exec.rs`.

The claims: an integer operation answers exactly the mathematical result, or
`Null` where that is outside `i64` or a divisor is zero (`arith_exact`); an
integer `sum` answers the mathematical total of its integers, or `Null` where
that total is outside `i64`, so it is the same in any row order
(`sum_exact`, `sum_perm`); and the 128-bit accumulator holding it never
overflows on fewer than 2⁶⁴ rows (`acc_fits_i128`). The model does not compute
a float sum, which depends on order; a float only marks the sum as floated.
Before the fix the total saturated at each row, and the order decided it
(`saturating_depends_on_order`).
-/

namespace Drsg.Sum

/-- The least `i64`. -/
def lo : Int := -2 ^ 63

/-- The greatest `i64`. -/
def hi : Int := 2 ^ 63 - 1

/-- `z` as an `i64`, or `None` past either end. -/
def fit (z : Int) : Option Int := if lo ≤ z ∧ z ≤ hi then some z else none

/-- An integer operator. -/
inductive Op
  | add
  | sub
  | mul
  | div
  deriving DecidableEq, Repr

/-- The mathematical result, division truncating toward zero as Rust's does. -/
def exact : Op → Int → Int → Int
  | .add, x, y => x + y
  | .sub, x, y => x - y
  | .mul, x, y => x * y
  | .div, x, y => x.tdiv y

/-- `arith` on two integers: `checked_add`, `checked_sub`, `checked_mul` and
`checked_div`, `None` read as `Null`. -/
def arith (op : Op) (x y : Int) : Option Int :=
  match op with
  | .div => if y = 0 then none else fit (x.tdiv y)
  | op => fit (exact op x y)

/-- `fit` answers a number exactly when it is in range, and it is that number. -/
theorem fit_eq_some (w z : Int) : fit w = some z ↔ z = w ∧ lo ≤ z ∧ z ≤ hi := by
  unfold fit
  split
  · constructor
    · intro h; cases h; omega
    · intro h; rw [h.1]
  · constructor
    · intro h; cases h
    · intro h; omega

/-- An integer operation answers the mathematical result exactly, or nothing:
never a wrapped number. -/
theorem arith_exact (op : Op) (x y z : Int) :
    arith op x y = some z ↔ (op = .div → y ≠ 0) ∧ z = exact op x y ∧ lo ≤ z ∧ z ≤ hi := by
  cases op
  case div =>
    simp only [arith, exact]
    split
    · simp_all
    · simp_all [fit_eq_some]
  all_goals simp [arith, exact, fit_eq_some]

/-- A row's value for the summed property. -/
inductive Val
  | int (i : Int)
  | float
  | null
  | other
  deriving DecidableEq, Repr

/-- `Acc::Sum`'s integer total and its floated mark. -/
structure Acc where
  ints : Int
  floated : Bool
  deriving DecidableEq, Repr

/-- `Acc::take` on a sum: an integer adds, a float marks it, the rest is skipped. -/
def take (a : Acc) : Val → Acc
  | .int i => { a with ints := a.ints + i }
  | .float => { a with floated := true }
  | _ => a

/-- The accumulator after every row, in order. -/
def fold (vs : List Val) : Acc := vs.foldl take ⟨0, false⟩

/-- `Acc::finish` on a sum: `none` when floated, whose value the model does not
compute; otherwise the total as an `i64`, `Null` past it. -/
def finish (a : Acc) : Option (Option Int) := if a.floated then none else some (fit a.ints)

/-- `sum` over the rows. -/
def sum (vs : List Val) : Option (Option Int) := finish (fold vs)

/-- The integers among the rows. -/
def ints (vs : List Val) : List Int := vs.filterMap fun | .int i => some i | _ => none

/-- A row is a float. -/
def isFloat : Val → Bool
  | .float => true
  | _ => false

/-- The fold from any start adds the rows' integers and marks any float. -/
theorem foldl_take (vs : List Val) (a : Acc) :
    vs.foldl take a = ⟨a.ints + (ints vs).sum, a.floated || vs.any isFloat⟩ := by
  induction vs generalizing a with
  | nil => simp [ints]
  | cons v vs ih =>
    rw [List.foldl_cons, ih]
    cases v <;> simp [take, ints, isFloat, Int.add_assoc]

/-- An integer sum is the mathematical total, or `Null` where that is outside `i64`. -/
theorem sum_exact (vs : List Val) (h : ∀ v ∈ vs, v ≠ .float) :
    sum vs = some (fit (ints vs).sum) := by
  have : vs.any isFloat = false := by
    simp only [List.any_eq_false]
    intro v hv; have := h v hv; cases v <;> simp_all [isFloat]
  simp [sum, fold, foldl_take, finish, this]

/-- A permuted list of integers has the same sum. -/
theorem perm_sum {l₁ l₂ : List Int} (p : l₁.Perm l₂) : l₁.sum = l₂.sum := by
  induction p with
  | nil => rfl
  | cons x _ ih => simp [ih]
  | swap x y l => simp only [List.sum_cons]; omega
  | trans _ _ ih₁ ih₂ => exact ih₁.trans ih₂

/-- So the order of the rows does not decide it. -/
theorem sum_perm (vs ws : List Val) (p : vs.Perm ws) (h : ∀ v ∈ vs, v ≠ .float) :
    sum vs = sum ws := by
  rw [sum_exact vs h, sum_exact ws (fun v hv => h v (p.mem_iff.2 hv))]
  have : (ints vs).Perm (ints ws) := p.filterMap _
  rw [perm_sum this]

/-- Every `i64` row added to the accumulator keeps it within `i128`, for fewer
than 2⁶⁴ rows: what `i128::from(i)` added to `ints` relies on. -/
theorem acc_fits_i128 (vs : List Val) (hv : ∀ i, Val.int i ∈ vs → lo ≤ i ∧ i ≤ hi)
    (hn : vs.length < 2 ^ 64) (k : Nat) :
    -2 ^ 127 ≤ (fold (vs.take k)).ints ∧ (fold (vs.take k)).ints ≤ 2 ^ 127 - 1 := by
  have bound : ∀ ws : List Val, (∀ i, Val.int i ∈ ws → lo ≤ i ∧ i ≤ hi) →
      -(ws.length * 2 ^ 63 : Int) ≤ (ints ws).sum ∧ (ints ws).sum ≤ ws.length * (2 ^ 63 - 1) := by
    intro ws
    induction ws with
    | nil => simp [ints]
    | cons w ws ih =>
      intro hw
      have ih := ih (fun i hi' => hw i (List.mem_cons_of_mem _ hi'))
      cases w with
      | int i =>
        have := hw i List.mem_cons_self
        simp only [ints, List.filterMap_cons, List.sum_cons, List.length_cons, lo, hi] at ih this ⊢
        push_cast; constructor <;> omega
      | _ =>
        simp only [ints, List.filterMap_cons, List.length_cons] at ih ⊢
        push_cast; constructor <;> omega
  have hk := bound (vs.take k) (fun i hi' => hv i (List.mem_of_mem_take hi'))
  have hl : (vs.take k).length < 2 ^ 64 := Nat.lt_of_le_of_lt (List.length_take_le' _ _) hn
  simp only [fold, foldl_take] at hk ⊢
  have : ((vs.take k).length : Int) < 2 ^ 64 := by exact_mod_cast hl
  constructor <;> omega

/-- The accumulator before the fix: an `i64` total saturating at each row. -/
def saturating (vs : List Int) : Int :=
  vs.foldl (fun t i => max lo (min hi (t + i))) 0

/-- Why it was replaced: the same three rows, in two orders, summed to two answers. -/
theorem saturating_depends_on_order :
    saturating [hi, 1, -1] = hi - 1 ∧ saturating [hi, -1, 1] = hi := by
  decide

end Drsg.Sum
