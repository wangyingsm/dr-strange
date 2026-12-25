/-!
How a Cypher predicate becomes a core filter
(`crates/dr-strange-parser/src/compile/truth.rs`).

openCypher gives a predicate three values: true, false and unknown. Core's
evaluator (`crates/dr-strange-core/src/compute/expr.rs`) has two, reads every
value but `true` as false, and calls `null = null` true. So the compiler builds,
for each predicate, the core filter where it is true and the one where it is
false (`is e want`).

A value expression is a leaf here: a property read gives any value, and so
does an arithmetic or a function, which the compiler passes through as it
passes a property. `x IN [a, b]` compiles as `x = a OR x = b` does, so it is
not a separate form. Floats are not modelled, so neither is `NaN`, which an
ordered comparison's negation drops.

The claim: core holds `is e want` on a row exactly where openCypher evaluates
`e` to `want` (`is_exact`), so a filter keeps a row exactly where openCypher
calls the predicate true (`filter_exact`). Compiling a predicate straight to
core instead keeps a row openCypher calls unknown (`two_valued_keeps_unknown`).
-/

namespace Drsg.Truth

/-- A property value. -/
inductive V where
  | null
  | int (n : Int)
  | str (s : String)
  | bool (b : Bool)
  deriving DecidableEq, Repr

/-- A comparison operator. -/
inductive Op where
  | eq | ne | lt | le | gt | ge
  deriving DecidableEq, Repr

/-- The order of two values of one type, `none` across types or with null. -/
def ord : V → V → Option Ordering
  | .int a, .int b => some (compare a b)
  | .str a, .str b => some (compare a b)
  | .bool a, .bool b => some (compare a.toNat b.toNat)
  | _, _ => none

/-- Whether an ordered comparison holds of an order. -/
def holds : Op → Ordering → Bool
  | .eq, o => o == .eq
  | .ne, o => o != .eq
  | .lt, o => o == .lt
  | .le, o => o != .gt
  | .gt, o => o == .gt
  | .ge, o => o != .lt

/-- A row: the value of each property, `null` where it is missing. -/
abbrev Row := Nat → V

/-! ## Core -/

/-- A core expression: `Expr` with the variants the compiler builds a filter from. -/
inductive C where
  | lit (v : V)
  | prop (k : Nat)
  | cmp (op : Op) (a b : C)
  | and (a b : C)
  | or (a b : C)
  | not (a : C)
  | isNull (a : C)
  deriving Repr

/-- Core's comparison: `values_eq` for `=` and `<>`, null equal to null;
false for an ordered comparison of values that do not order. -/
def cmp2 (op : Op) (x y : V) : Bool :=
  match op with
  | .eq => decide (x = y)
  | .ne => !decide (x = y)
  | op => match ord x y with
    | some o => holds op o
    | none => false

/-- What a filter keeps: `true`, and nothing else. -/
def isTrue (v : V) : Bool := v == .bool true

/-- Core's `eval`. -/
def eval2 (r : Row) : C → V
  | .lit v => v
  | .prop k => r k
  | .cmp op a b => .bool (cmp2 op (eval2 r a) (eval2 r b))
  | .and a b => .bool (isTrue (eval2 r a) && isTrue (eval2 r b))
  | .or a b => .bool (isTrue (eval2 r a) || isTrue (eval2 r b))
  | .not a => .bool (!isTrue (eval2 r a))
  | .isNull a => .bool (eval2 r a == .null)

/-! ## openCypher -/

/-- A Cypher expression: a value leaf, or a predicate. -/
inductive E where
  | lit (v : V)
  | prop (k : Nat)
  | cmp (op : Op) (a b : E)
  | and (a b : E)
  | or (a b : E)
  | not (a : E)
  | isNull (a : E)
  deriving Repr

/-- A predicate rather than a value (`is_truth`). -/
def truth : E → Bool
  | .lit _ | .prop _ => false
  | _ => true

/-- A value read as a predicate: a boolean, else unknown. -/
def truthOf : V → Option Bool
  | .bool b => some b
  | _ => none

/-- A truth value read as a value: unknown is null. -/
def asV : Option Bool → V
  | some b => .bool b
  | none => .null

/-- The value of `e`, given its truth value `t` where it is a predicate. -/
def valOf (r : Row) (e : E) (t : Option Bool) : V :=
  match e with
  | .lit v => v
  | .prop k => r k
  | _ => asV t

/-- openCypher's comparison: unknown with null, false for `=` across types,
unknown for an ordered comparison across types. -/
def cmp3 (op : Op) (x y : V) : Option Bool :=
  if x = .null ∨ y = .null then none
  else match op with
    | .eq => some (decide (x = y))
    | .ne => some (!decide (x = y))
    | op => (ord x y).map (holds op)

/-- Kleene's `AND`. -/
def and3 : Option Bool → Option Bool → Option Bool
  | some false, _ => some false
  | _, some false => some false
  | some true, some true => some true
  | _, _ => none

/-- Kleene's `OR`. -/
def or3 : Option Bool → Option Bool → Option Bool
  | some true, _ => some true
  | _, some true => some true
  | some false, some false => some false
  | _, _ => none

/-- openCypher's value of a predicate. -/
def eval3 (r : Row) : E → Option Bool
  | .lit v => truthOf v
  | .prop k => truthOf (r k)
  | .cmp op a b => cmp3 op (valOf r a (eval3 r a)) (valOf r b (eval3 r b))
  | .and a b => and3 (eval3 r a) (eval3 r b)
  | .or a b => or3 (eval3 r a) (eval3 r b)
  | .not a => (eval3 r a).map (!·)
  | .isNull a => some (valOf r a (eval3 r a) == .null)

/-! ## The compiler -/

/-- A value leaf as core reads it (`value`). -/
def val : E → C
  | .lit v => .lit v
  | .prop k => .prop k
  | _ => .lit .null

/-- A constant that is not null (`never_null`). -/
def neverNull : E → Bool
  | .lit v => v != .null
  | _ => false

/-- What a comparison operand holds (`Kind`): a boolean, or another non-null
value. -/
inductive Kind where
  | b (x : Bool)
  | other
  deriving DecidableEq, Repr

/-- openCypher's `a op b` for operands of these kinds (`outcome`). -/
def outcome : Op → Kind → Kind → Option Bool
  | .eq, .b x, .b y => some (x == y)
  | .ne, .b x, .b y => some (x != y)
  | .lt, .b x, .b y => some (!x && y)
  | .le, .b x, .b y => some (!x || y)
  | .gt, .b x, .b y => some (x && !y)
  | .ge, .b x, .b y => some (x || !y)
  | .eq, _, _ => some false
  | .ne, _, _ => some true
  | _, _, _ => none

/-- The kinds an operand can hold, each with where it does (`cases`); `f`
compiles it as a predicate. -/
def casesOf (e : E) (f : Bool → C) : List (Kind × C) :=
  if truth e then [(.b true, f true), (.b false, f false)]
  else
    let v := val e
    [(.b true, .cmp .eq v (.lit (.bool true))),
     (.b false, .cmp .eq v (.lit (.bool false))),
     (.other, .and (.and (.not (.isNull v)) (.cmp .ne v (.lit (.bool true))))
        (.cmp .ne v (.lit (.bool false))))]

/-- The disjunction of `cs`, false when there is none (`balanced`). -/
def orAll : List C → C
  | [] => .lit (.bool false)
  | c :: cs => .or c (orAll cs)

/-- The ordered comparison true where `op` is false between orderable values. -/
def converse : Op → Op
  | .lt => .ge
  | .le => .gt
  | .gt => .le
  | .ge => .lt
  | .eq => .ne
  | .ne => .eq

/-- Where `a op b` is `want` (`compare`); `fa` and `fb` compile the operands as
predicates. -/
def compareC (op : Op) (a b : E) (fa fb : Bool → C) (want : Bool) : C :=
  if !truth a && !truth b then
    let x := val a
    let y := val b
    match op with
    | .eq | .ne =>
      if (op == .eq) == want then
        if neverNull a || neverNull b then .cmp .eq x y
        else .and (.not (.isNull x)) (.cmp .eq x y)
      else
        let u := if neverNull b then .cmp .ne x y else .and (.not (.isNull y)) (.cmp .ne x y)
        if neverNull a then u else .and (.not (.isNull x)) u
    | o => .cmp (if want then o else converse o) x y
  else
    orAll ((casesOf a fa).flatMap fun p => (casesOf b fb).filterMap fun q =>
      if outcome op p.1 q.1 = some want then some (.and p.2 q.2) else none)

/-- Where `e` has the truth value `want` (`Env::is`). -/
def is : E → Bool → C
  | .lit v, want => .cmp .eq (.lit v) (.lit (.bool want))
  | .prop k, want => .cmp .eq (.prop k) (.lit (.bool want))
  | .and a b, want =>
    if want then .and (is a true) (is b true) else .or (is a false) (is b false)
  | .or a b, want =>
    if want then .or (is a true) (is b true) else .and (is a false) (is b false)
  | .not x, want => is x (!want)
  | .isNull x, want =>
    if truth x then
      let known := C.or (is x true) (is x false)
      if want then .not known else known
    else if want then .isNull (val x) else .not (.isNull (val x))
  | .cmp op a b, want => compareC op a b (is a) (is b) want

/-! ## Proofs -/

set_option linter.unusedSimpArgs false

/-- The kind of a value, `none` for null. -/
def kindOf : V → Option Kind
  | .null => none
  | .bool x => some (.b x)
  | _ => some .other

/-- A filter keeps a boolean exactly where it is `true`. -/
theorem isTrue_bool (b : Bool) : isTrue (.bool b) = b := by
  cases b <;> rfl

/-- A disjunction holds where one of its parts does. -/
theorem orAll_true (r : Row) (cs : List C) :
    isTrue (eval2 r (orAll cs)) = true ↔ ∃ c ∈ cs, isTrue (eval2 r c) = true := by
  induction cs with
  | nil => simp [orAll, eval2, isTrue]
  | cons c cs ih => simp [orAll, eval2, isTrue_bool, ih]

/-- A value leaf reads as core reads it. -/
theorem eval2_val (r : Row) (e : E) (h : truth e = false) :
    eval2 r (val e) = valOf r e none := by
  cases e <;> simp_all [truth, val, valOf, eval2]

/-- Each case of an operand holds exactly where the operand has that kind. -/
theorem cases_exact (r : Row) (e : E) (f : Bool → C)
    (hf : ∀ w, isTrue (eval2 r (f w)) = true ↔ eval3 r e = some w) :
    ∀ p ∈ casesOf e f,
      (isTrue (eval2 r p.2) = true ↔ kindOf (valOf r e (eval3 r e)) = some p.1) := by
  intro p hp
  unfold casesOf at hp
  split at hp
  · rename_i ht
    have hv : valOf r e (eval3 r e) = asV (eval3 r e) := by
      cases e <;> simp_all [truth, valOf]
    simp only [List.mem_cons, List.mem_nil_iff, or_false] at hp
    rcases hp with rfl | rfl <;> rw [hf, hv] <;>
      cases h : eval3 r e <;> simp [asV, kindOf]
  · rename_i ht
    have hv : eval2 r (val e) = valOf r e (eval3 r e) := by
      cases e <;> simp_all [truth, val, valOf, eval2]
    simp only [List.mem_cons, List.mem_nil_iff, or_false] at hp
    rcases hp with rfl | rfl | rfl <;>
      simp only [eval2, isTrue_bool, cmp2, hv] <;>
      cases valOf r e (eval3 r e) <;> simp [kindOf, isTrue] <;>
      first | (rename_i b; cases b <;> simp) | skip

/-- A predicate's value is a boolean or null. -/
theorem valOf_truth (r : Row) (e : E) (h : truth e = true) :
    valOf r e (eval3 r e) = asV (eval3 r e) := by
  cases e <;> simp_all [truth, valOf]

/-- `outcome` is openCypher's comparison, read off the operands' kinds, when one
of them is a boolean. -/
theorem outcome_exact (op : Op) (x y : V) (ka kb : Kind)
    (hx : kindOf x = some ka) (hy : kindOf y = some kb)
    (hb : (∃ b, x = .bool b) ∨ (∃ b, y = .bool b)) :
    cmp3 op x y = outcome op ka kb := by
  rcases hb with ⟨b, rfl⟩ | ⟨b, rfl⟩
  · simp [kindOf] at hx; subst hx
    cases y <;> simp [kindOf] at hy <;> subst hy <;>
      cases op <;> cases b <;> (try rename_i c; try cases c) <;> rfl
  · simp [kindOf] at hy; subst hy
    cases x <;> simp [kindOf] at hx <;> subst hx <;>
      cases op <;> cases b <;> (try rename_i c; try cases c) <;> rfl

/-- The comparison of two value leaves is exact. -/
theorem compare_values (r : Row) (op : Op) (a b : E) (fa fb : Bool → C) (want : Bool)
    (ha : truth a = false) (hb : truth b = false) :
    isTrue (eval2 r (compareC op a b fa fb want)) = true ↔
      cmp3 op (valOf r a none) (valOf r b none) = some want := by
  have nn : ∀ e : E, truth e = false → neverNull e = true → valOf r e none ≠ .null := by
    intro e he hn; cases e <;> simp_all [truth, neverNull, valOf]
  have na := nn a ha
  have nb := nn b hb
  have va := eval2_val r a ha
  have vb := eval2_val r b hb
  simp only [compareC, ha, hb, Bool.not_false, Bool.and_self, ite_true]
  generalize valOf r a none = x at na va
  generalize valOf r b none = y at nb vb
  cases op <;> cases want <;>
    simp only [beq_self_eq_true, reduceCtorEq, Bool.false_eq_true, ite_true, ite_false,
      decide_true, decide_false, beq_iff_eq] <;>
    (try split) <;> (try split) <;>
    simp_all [eval2, isTrue_bool, isTrue, cmp2, cmp3, converse] <;>
    cases x <;> cases y <;> simp_all [ord, holds] <;>
    (try rename_i a b; try (rcases Int.lt_trichotomy a b with h | h | h)) <;>
    (try rename_i a b; try (rcases lt_trichotomy a b with h | h | h)) <;>
    simp_all [compare, compareOfLessAndEq, Int.lt_irrefl, Int.le_of_lt] <;>
    (try omega) <;> (try (rename_i c d; cases c <;> cases d <;> simp_all))

/-- Equality with a boolean is reading the value as a predicate. -/
theorem truthOf_iff (v : V) (w : Bool) : decide (v = .bool w) = true ↔ truthOf v = some w := by
  cases v <;> simp [truthOf]

/-- Kleene's `AND`, by the value it takes. -/
theorem and3_iff (x y : Option Bool) (w : Bool) :
    and3 x y = some w ↔
      if w then x = some true ∧ y = some true else x = some false ∨ y = some false := by
  rcases x with _ | ⟨_ | _⟩ <;> rcases y with _ | ⟨_ | _⟩ <;> cases w <;> simp [and3]

/-- Kleene's `OR`, by the value it takes. -/
theorem or3_iff (x y : Option Bool) (w : Bool) :
    or3 x y = some w ↔
      if w then x = some true ∨ y = some true else x = some false ∧ y = some false := by
  rcases x with _ | ⟨_ | _⟩ <;> rcases y with _ | ⟨_ | _⟩ <;> cases w <;> simp [or3]

/-- `is e want` holds in core exactly where openCypher evaluates `e` to `want`. -/
theorem is_exact (r : Row) (e : E) :
    ∀ want, isTrue (eval2 r (is e want)) = true ↔ eval3 r e = some want := by
  induction e with
  | lit v =>
    intro want; simp only [is, eval2, cmp2, isTrue_bool, eval3]; exact truthOf_iff v want
  | prop k =>
    intro want; simp only [is, eval2, cmp2, isTrue_bool, eval3]; exact truthOf_iff (r k) want
  | and a b iha ihb =>
    intro want
    rw [eval3, and3_iff]
    cases want <;> simp [is, eval2, isTrue_bool, iha, ihb]
  | or a b iha ihb =>
    intro want
    rw [eval3, or3_iff]
    cases want <;> simp [is, eval2, isTrue_bool, iha, ihb]
  | not a ih =>
    intro want
    simp only [is, ih, eval3]
    cases eval3 r a <;> cases want <;> simp
  | isNull a ih =>
    intro want
    simp only [is, eval3]
    split
    · rename_i ht
      rw [valOf_truth r a ht]
      have hp := ih true
      have hq := ih false
      cases h : eval3 r a with
      | none =>
        simp [h] at hp hq
        cases want <;> simp [eval2, isTrue_bool, hp, hq, asV]
      | some x =>
        cases x <;> simp [h] at hp hq <;> cases want <;> simp [eval2, isTrue_bool, hp, hq, asV]
    · rename_i ht
      have hv := eval2_val r a (by simpa using ht)
      have hv' : valOf r a (eval3 r a) = valOf r a none := by
        cases a <;> simp_all [truth, valOf]
      rw [hv']
      cases want <;> simp [eval2, isTrue_bool, hv]
  | cmp op a b iha ihb =>
    intro want
    simp only [is, eval3]
    by_cases hv : truth a = false ∧ truth b = false
    · obtain ⟨ha, hb⟩ := hv
      have ea : valOf r a (eval3 r a) = valOf r a none := by cases a <;> simp_all [truth, valOf]
      have eb : valOf r b (eval3 r b) = valOf r b none := by cases b <;> simp_all [truth, valOf]
      rw [ea, eb]
      exact compare_values r op a b (is a) (is b) want ha hb
    · have hc : (!truth a && !truth b) = false := by
        cases h1 : truth a <;> cases h2 : truth b <;> simp_all
      simp only [compareC, hc, Bool.false_eq_true, ite_false]
      rw [orAll_true]
      have ca := cases_exact r a (is a) iha
      have cb := cases_exact r b (is b) ihb
      have bool_or_null : ∀ e : E, truth e = true →
          (∃ x, valOf r e (eval3 r e) = .bool x) ∨ valOf r e (eval3 r e) = .null := by
        intro e he; rw [valOf_truth r e he]; cases eval3 r e <;> simp [asV]
      constructor
      · rintro ⟨c, hc, htrue⟩
        simp only [List.mem_flatMap, List.mem_filterMap] at hc
        obtain ⟨p, hp, q, hq, hc⟩ := hc
        split at hc
        · rename_i ho
          cases hc
          simp only [eval2, isTrue_bool, Bool.and_eq_true] at htrue
          have kx := (ca p hp).1 htrue.1
          have ky := (cb q hq).1 htrue.2
          rw [← ho]
          apply outcome_exact op _ _ _ _ kx ky
          cases h1 : truth a
          · cases h2 : truth b
            · exact absurd ⟨h1, h2⟩ hv
            · rcases bool_or_null b h2 with h | h
              · exact Or.inr h
              · rw [h] at ky; simp [kindOf] at ky
          · rcases bool_or_null a h1 with h | h
            · exact Or.inl h
            · rw [h] at kx; simp [kindOf] at kx
        · cases hc
      · intro h3
        have known : ∀ x y, cmp3 op x y = some want → x ≠ .null ∧ y ≠ .null := by
          intro x y h; constructor <;> intro hn <;> simp [cmp3, hn] at h
        obtain ⟨nx, ny⟩ := known _ _ h3
        obtain ⟨ka, hka⟩ : ∃ k, kindOf (valOf r a (eval3 r a)) = some k := by
          revert nx; cases valOf r a (eval3 r a) <;> simp [kindOf]
        obtain ⟨kb, hkb⟩ : ∃ k, kindOf (valOf r b (eval3 r b)) = some k := by
          revert ny; cases valOf r b (eval3 r b) <;> simp [kindOf]
        have hbool : (∃ x, valOf r a (eval3 r a) = .bool x) ∨
            (∃ x, valOf r b (eval3 r b) = .bool x) := by
          cases h1 : truth a
          · cases h2 : truth b
            · exact absurd ⟨h1, h2⟩ hv
            · rcases bool_or_null b h2 with h | h
              · exact Or.inr h
              · exact absurd h ny
          · rcases bool_or_null a h1 with h | h
            · exact Or.inl h
            · exact absurd h nx
        have ho := outcome_exact op _ _ _ _ hka hkb hbool
        rw [h3] at ho
        have has : ∀ (e : E) (f : Bool → C) (k : Kind),
            kindOf (valOf r e (eval3 r e)) = some k → ∃ p ∈ casesOf e f, p.1 = k := by
          intro e f k hk
          unfold casesOf
          split
          · rename_i ht
            rw [valOf_truth r e ht] at hk
            cases h : eval3 r e <;> rw [h] at hk <;> simp [asV, kindOf] at hk
            subst hk; rename_i x; cases x <;> simp
          · cases k with
            | b x => cases x <;> simp
            | other => simp
        obtain ⟨p, hp, hpk⟩ := has a (is a) ka hka
        obtain ⟨q, hq, hqk⟩ := has b (is b) kb hkb
        refine ⟨.and p.2 q.2, ?_, ?_⟩
        · simp only [List.mem_flatMap, List.mem_filterMap]
          refine ⟨p, hp, q, hq, ?_⟩
          rw [hpk, hqk, ← ho]; simp
        · simp only [eval2, isTrue_bool, Bool.and_eq_true]
          exact ⟨(ca p hp).2 (hpk ▸ hka), (cb q hq).2 (hqk ▸ hkb)⟩

/-- A filter keeps a row exactly where openCypher calls the predicate true. -/
theorem filter_exact (r : Row) (e : E) :
    isTrue (eval2 r (is e true)) = true ↔ eval3 r e = some true :=
  is_exact r e true

/-- The predicate compiled straight to core, as if core were three-valued. -/
def direct : E → C
  | .lit v => .lit v
  | .prop k => .prop k
  | .cmp op a b => .cmp op (direct a) (direct b)
  | .and a b => .and (direct a) (direct b)
  | .or a b => .or (direct a) (direct b)
  | .not a => .not (direct a)
  | .isNull a => .isNull (direct a)

/-- Compiled straight to core, `(n.a > 1) = false` keeps a node with no `a`,
which openCypher calls unknown. -/
theorem two_valued_keeps_unknown :
    let e := E.cmp .eq (.cmp .gt (.prop 0) (.lit (.int 1))) (.lit (.bool false))
    isTrue (eval2 (fun _ => .null) (direct e)) = true ∧ eval3 (fun _ => .null) e = none := by
  decide

end Drsg.Truth
