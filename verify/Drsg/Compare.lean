/-!
Comparing an integer with a float: `cmp_int_float` and `cmp_int_float_partial`
in `crates/dr-strange-core/src/compute/expr.rs`, which `ORDER BY`, `DISTINCT`
and `WHERE` use for an `Int` against a `Float`.

A float is read as its exact value, `m · 2^e`. The algorithm rounds the integer
to a float, compares the two in IEEE `totalOrder`, and only when they tie
compares in integers. The claim: for any rounding with the three properties
IEEE round-to-nearest has (`Rounding`), that answers the exact comparison of
the integer with the float's value (`cmp_exact`), and a filter's partial
comparison the same with `NaN` incomparable and `-0.0` equal to `0`
(`partial_exact`). Before the fix a filter compared the rounded integer alone,
so `2⁵³ + 1` was equal to the float `2⁵³` (`rounded_alone_ties`).
-/

namespace Drsg.Compare

/-- An `f64`: a NaN, an infinity or a zero, each with its sign, or a finite
nonzero `m · 2^e`. -/
inductive F
  | nan (neg : Bool)
  | inf (neg : Bool)
  | zero (neg : Bool)
  | fin (m : Int) (e : Int)
  deriving DecidableEq, Repr

/-- The order of two integers. -/
def cmpI (a b : Int) : Ordering := if a < b then .lt else if a = b then .eq else .gt

/-- Where an integer stands against `y` in IEEE `totalOrder`, exactly: below a
positive NaN and above a negative one, likewise the infinities, `0` read as
`+0.0`, which is above `-0.0`, and a finite value compared exactly. -/
def ct (x : Int) : F → Ordering
  | .nan neg => if neg then .gt else .lt
  | .inf neg => if neg then .gt else .lt
  | .zero neg => if x = 0 then (if neg then .gt else .eq) else cmpI x 0
  | .fin m e => if 0 ≤ e then cmpI x (m * 2 ^ e.toNat) else cmpI (x * 2 ^ (-e).toNat) m

/-- What the proof needs of `x as f64` on an `i64`, read as the integer the
float is: properties of IEEE round-to-nearest, which the test checks. -/
structure Rounding where
  /-- The value of `x as f64`. -/
  rnd : Int → Int
  /-- Rounding never carries an integer across a float. -/
  below : ∀ x y, ct x y = .lt → ct (rnd x) y ≠ .gt
  /-- Likewise from above. -/
  above : ∀ x y, ct x y = .gt → ct (rnd x) y ≠ .lt
  /-- An integer that is a float's value is that float. -/
  exact : ∀ x y, ct x y = .eq → rnd x = x
  /-- An `i64` rounds to at most 2⁶³ either way. -/
  range : ∀ x, -2 ^ 63 ≤ x → x < 2 ^ 63 → -2 ^ 63 ≤ rnd x ∧ rnd x ≤ 2 ^ 63

/-- The properties are consistent: exact arithmetic has them. -/
def exactRounding : Rounding where
  rnd := id
  below := by intro x y h; simp [h]
  above := by intro x y h; simp [h]
  exact := by intro x y _; rfl
  range := by intro x h1 h2; simp only [id]; omega

/-- An `f64` from its bits: sign, 11-bit exponent, 52-bit fraction. -/
def decode (b : Nat) : F :=
  let neg := b / 2 ^ 63 % 2 == 1
  let ex : Nat := b / 2 ^ 52 % 2048
  let fr : Nat := b % 2 ^ 52
  let signed (m : Nat) : Int := if neg then -(m : Int) else m
  if ex = 2047 then (if fr = 0 then .inf neg else .nan neg)
  else if ex = 0 then (if fr = 0 then .zero neg else .fin (signed fr) (-1074))
  else .fin (signed (fr + 2 ^ 52)) ((ex : Int) - 1075)

/-- `y as i64` for a finite `y` in range: its value truncated. -/
def trunc : F → Int
  | .fin m e => if 0 ≤ e then m * 2 ^ e.toNat else m.tdiv (2 ^ (-e).toNat)
  | _ => 0

/-- `y >= 2⁶³` on a finite `y`. -/
def big (y : F) : Bool := ct (2 ^ 63) y != .gt

/-- `cmp_int_float`. -/
def cmpIntFloat (r : Rounding) (x : Int) (y : F) : Ordering :=
  match ct (r.rnd x) y with
  | .eq => if big y then .lt else cmpI x (trunc y)
  | o => o

theorem cmpI_eq (a b : Int) : cmpI a b = .eq ↔ a = b := by
  unfold cmpI; split <;> (try split) <;> simp_all <;> omega

theorem cmpI_lt (a b : Int) : cmpI a b = .lt ↔ a < b := by
  unfold cmpI; split <;> (try split) <;> simp_all <;> omega

theorem cmpI_gt (a b : Int) : cmpI a b = .gt ↔ b < a := by
  unfold cmpI; split <;> (try split) <;> simp_all <;> omega

/-- Where a float ties with an integer `n`, its comparisons are `n`'s. -/
theorem tie (n x : Int) (y : F) (h : ct n y = .eq) : ct x y = cmpI x n ∧ trunc y = n ∧
    (big y = true ↔ 2 ^ 63 ≤ n) := by
  cases y with
  | nan neg => cases neg <;> simp [ct] at h
  | inf neg => cases neg <;> simp [ct] at h
  | zero neg =>
    have hn : n = 0 ∧ neg = false := by
      cases neg <;> simp only [ct, cmpI] at h <;> (repeat' split at h) <;> simp_all <;> omega
    obtain ⟨rfl, rfl⟩ := hn
    refine ⟨?_, rfl, by decide⟩
    simp only [ct, Bool.false_eq_true, ite_false]
    split <;> simp_all [cmpI]
  | fin m e =>
    simp only [ct] at h
    by_cases he : 0 ≤ e
    · simp only [he, ite_true] at h
      have hn : n = m * 2 ^ e.toNat := (cmpI_eq _ _).1 h
      simp only [ct, he, ite_true, trunc, big]
      refine ⟨by rw [hn], by rw [hn], ?_⟩
      rw [← hn]; simp only [bne_iff_ne, ne_eq, cmpI_gt]
      cases hc : cmpI (2 ^ 63) n <;> simp_all [cmpI_gt, cmpI_eq, cmpI_lt] <;> omega
    · simp only [he, ite_false] at h
      have hm : n * 2 ^ (-e).toNat = m := (cmpI_eq _ _).1 h
      have hp : (0 : Int) < 2 ^ (-e).toNat := Int.pow_pos (by decide)
      simp only [ct, he, ite_false, trunc, big]
      generalize (2 : Int) ^ (-e).toNat = P at *
      subst hm
      refine ⟨?_, Int.mul_tdiv_cancel _ (Int.ne_of_gt hp), ?_⟩
      · have h1 : x * P < n * P ↔ x < n := Int.mul_lt_mul_right hp
        have h2 : x * P = n * P ↔ x = n :=
          ⟨Int.eq_of_mul_eq_mul_right (Int.ne_of_gt hp), fun h => by rw [h]⟩
        simp only [cmpI, h1, h2]
      · have h3 : n * P < 2 ^ 63 * P ↔ n < 2 ^ 63 := Int.mul_lt_mul_right hp
        have hg : cmpI (2 ^ 63 * P) (n * P) = .gt ↔ n < 2 ^ 63 := (cmpI_gt _ _).trans h3
        cases hc : cmpI (2 ^ 63 * P) (n * P) <;> simp only [hc] at hg <;> simp at hg ⊢ <;> omega

/-- `cmp_int_float` answers the exact comparison of an `i64` with any `f64`
value in `totalOrder`. -/
theorem cmp_exact (r : Rounding) (x : Int) (y : F) (lo : -2 ^ 63 ≤ x) (hi : x < 2 ^ 63) :
    cmpIntFloat r x y = ct x y := by
  unfold cmpIntFloat
  cases hr : ct (r.rnd x) y with
  | eq =>
    obtain ⟨hc, ht, hb⟩ := tie _ x y hr
    have := r.range x lo hi
    simp only
    rw [hc]
    split
    · have := hb.1 ‹_›
      unfold cmpI; split <;> (try split) <;> first | rfl | omega
    · rw [ht]
  | lt =>
    simp only
    cases hx : ct x y
    · rfl
    · rw [r.exact x y hx, hx] at hr; cases hr
    · exact absurd hr (r.above x y hx)
  | gt =>
    simp only
    cases hx : ct x y
    · exact absurd hr (r.below x y hx)
    · rw [r.exact x y hx, hx] at hr; cases hr
    · rfl

/-- `cmp_int_float_partial`: `NaN` is incomparable, and `-0.0` is read as `0.0`. -/
def cmpPartial (r : Rounding) (x : Int) (y : F) : Option Ordering :=
  match y with
  | .nan _ => none
  | .zero _ => some (cmpIntFloat r x (.zero false))
  | y => some (cmpIntFloat r x y)

/-- What a filter compares: the integer against the float's real value, a zero
of either sign being `0`, and nothing against a NaN. -/
def specPartial (x : Int) : F → Option Ordering
  | .nan _ => none
  | .zero _ => some (cmpI x 0)
  | y => some (ct x y)

/-- A filter's comparison of an `i64` with an `f64` is the exact one. -/
theorem partial_exact (r : Rounding) (x : Int) (y : F) (lo : -2 ^ 63 ≤ x) (hi : x < 2 ^ 63) :
    cmpPartial r x y = specPartial x y := by
  cases y <;> simp only [cmpPartial, specPartial, cmp_exact r x _ lo hi]
  simp only [ct, Bool.false_eq_true, ite_false]
  split <;> simp_all [cmpI]

/-- The filter before the fix: the rounded integer against the float, and no more. -/
def roundedAlone (r : Rounding) (x : Int) (y : F) : Ordering := ct (r.rnd x) y

/-- Why: `2⁵³ + 1` rounds to `2⁵³`, so it tied with the float `2⁵³` it exceeds. -/
theorem rounded_alone_ties (r : Rounding) (h : r.rnd (2 ^ 53 + 1) = 2 ^ 53) :
    roundedAlone r (2 ^ 53 + 1) (.fin 1 53) = .eq ∧ ct (2 ^ 53 + 1) (.fin 1 53) = .gt := by
  simp only [roundedAlone, h]
  decide

end Drsg.Compare
