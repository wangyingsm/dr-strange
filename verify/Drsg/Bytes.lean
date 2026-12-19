/-!
Bytes, big-endian integers and the byte order a sorted key-value store uses.

A byte is a `Nat` below 256 and a byte string a `List Nat`, so the proofs run on
plain naturals; `Bytes.ok` states the bound where a theorem needs it.
-/

namespace Drsg

/-- Every element of a byte string is below 256. -/
def Bytes.ok (bs : List Nat) : Prop := ∀ b ∈ bs, b < 256

/-- `n` as `w` big-endian bytes, keeping only its low `8 * w` bits. -/
def be : Nat → Nat → List Nat
  | 0, _ => []
  | w + 1, n => be w (n / 256) ++ [n % 256]

/-- The number a big-endian byte string spells. -/
def unbe (bs : List Nat) : Nat := bs.foldl (fun acc b => acc * 256 + b) 0

/-- Lexicographic order on byte strings, a proper prefix first: how Rust orders
`[u8]` and how the store orders its keys. -/
def lexLt : List Nat → List Nat → Prop
  | [], [] => False
  | [], _ :: _ => True
  | _ :: _, [] => False
  | a :: as, b :: bs => a < b ∨ (a = b ∧ lexLt as bs)

theorem lexLt_irrefl (xs : List Nat) : ¬ lexLt xs xs := by
  induction xs with
  | nil => simp [lexLt]
  | cons a as ih => simp [lexLt, ih]

/-- Two keys whose leading fields have the same width compare by those fields
first and by what follows only when they are equal. -/
theorem lexLt_append {xs ys : List Nat} (h : xs.length = ys.length) (as bs : List Nat) :
    lexLt (xs ++ as) (ys ++ bs) ↔ lexLt xs ys ∨ (xs = ys ∧ lexLt as bs) := by
  induction xs generalizing ys with
  | nil =>
    cases ys with
    | nil => simp [lexLt]
    | cons => simp at h
  | cons x xs ih =>
    cases ys with
    | nil => simp at h
    | cons y ys =>
      simp only [List.length_cons, Nat.add_right_cancel_iff] at h
      simp only [List.cons_append, lexLt, ih h, List.cons.injEq]
      constructor
      · rintro (h1 | ⟨rfl, h2 | ⟨rfl, h3⟩⟩)
        · exact Or.inl (Or.inl h1)
        · exact Or.inl (Or.inr ⟨rfl, h2⟩)
        · exact Or.inr ⟨⟨rfl, rfl⟩, h3⟩
      · rintro ((h1 | ⟨rfl, h2⟩) | ⟨⟨rfl, rfl⟩, h3⟩)
        · exact Or.inl h1
        · exact Or.inr ⟨rfl, Or.inl h2⟩
        · exact Or.inr ⟨rfl, Or.inr ⟨rfl, h3⟩⟩

/-- A key that begins with a shorter key's whole leading field sorts by that
field alone: everything of one plane sorts before everything of the next. -/
theorem lexLt_append_of_lt {xs ys : List Nat} (h : xs.length = ys.length)
    (hlt : lexLt xs ys) (as bs : List Nat) : lexLt (xs ++ as) (ys ++ bs) :=
  (lexLt_append h as bs).2 (Or.inl hlt)

@[simp] theorem be_length (w n : Nat) : (be w n).length = w := by
  induction w generalizing n with
  | zero => rfl
  | succ w ih => simp [be, ih]

theorem be_ok (w n : Nat) : Bytes.ok (be w n) := by
  induction w generalizing n with
  | zero => simp [Bytes.ok, be]
  | succ w ih =>
    intro b hb
    simp only [be, List.mem_append, List.mem_singleton] at hb
    rcases hb with hb | rfl
    · exact ih _ b hb
    · exact Nat.mod_lt _ (by decide)

/-- Induction from the right end of a list, as big-endian decoding reads it. -/
theorem snoc_ind {P : List Nat → Prop} (nil : P [])
    (snoc : ∀ xs x, P xs → P (xs ++ [x])) (xs : List Nat) : P xs := by
  rw [← List.reverse_reverse xs]
  generalize xs.reverse = ys
  induction ys with
  | nil => exact nil
  | cons y ys ih => rw [List.reverse_cons]; exact snoc _ _ ih

theorem unbe_append_single (xs : List Nat) (x : Nat) :
    unbe (xs ++ [x]) = unbe xs * 256 + x := by
  simp [unbe, List.foldl_append]

theorem div_lt_pow {n w : Nat} (h : n < 256 ^ (w + 1)) : n / 256 < 256 ^ w := by
  rw [Nat.pow_succ] at h
  exact Nat.div_lt_of_lt_mul (by rw [Nat.mul_comm]; exact h)

/-- Decoding undoes encoding for any number that fits the width. -/
theorem unbe_be {w n : Nat} (h : n < 256 ^ w) : unbe (be w n) = n := by
  induction w generalizing n with
  | zero => simp [Nat.pow_zero] at h; subst h; rfl
  | succ w ih =>
    rw [be, unbe_append_single, ih (div_lt_pow h)]
    omega

/-- Encoding undoes decoding for any byte string of the width: a parser that
accepts a key accepts only the key its fields encode to. -/
theorem be_unbe {xs : List Nat} (hok : Bytes.ok xs) : be xs.length (unbe xs) = xs := by
  induction xs using snoc_ind with
  | nil => rfl
  | snoc xs x ih =>
    have hx : x < 256 := hok x (by simp)
    have hxs : Bytes.ok xs := fun b hb => hok b (by simp [hb])
    simp only [List.length_append, List.length_singleton, be, unbe_append_single]
    have h1 : (unbe xs * 256 + x) / 256 = unbe xs := by omega
    have h2 : (unbe xs * 256 + x) % 256 = x := by omega
    rw [h1, h2, ih hxs]

theorem unbe_lt {xs : List Nat} (hok : Bytes.ok xs) : unbe xs < 256 ^ xs.length := by
  induction xs using snoc_ind with
  | nil => simp [unbe]
  | snoc xs x ih =>
    have hx : x < 256 := hok x (by simp)
    have hxs : Bytes.ok xs := fun b hb => hok b (by simp [hb])
    have := ih hxs
    rw [unbe_append_single, List.length_append, List.length_singleton, Nat.pow_succ]
    have : (unbe xs + 1) * 256 ≤ 256 ^ xs.length * 256 := Nat.mul_le_mul_right _ this
    omega

/-- Byte order is numeric order, for numbers that fit the width. -/
theorem be_lt_iff {w n m : Nat} (hn : n < 256 ^ w) (hm : m < 256 ^ w) :
    lexLt (be w n) (be w m) ↔ n < m := by
  induction w generalizing n m with
  | zero =>
    simp [Nat.pow_zero] at hn hm
    subst hn; subst hm; simp [be, lexLt]
  | succ w ih =>
    have hq := div_lt_pow hn
    have hr := div_lt_pow hm
    simp only [be]
    rw [lexLt_append (by simp), ih hq hr]
    have heq : be w (n / 256) = be w (m / 256) ↔ n / 256 = m / 256 := by
      constructor
      · intro e
        have := congrArg unbe e
        rwa [unbe_be hq, unbe_be hr] at this
      · intro e; rw [e]
    rw [heq]
    simp only [lexLt, and_false, or_false]
    constructor
    · rintro (h | ⟨h1, h2⟩) <;> omega
    · intro h
      by_cases e : n / 256 = m / 256
      · exact Or.inr ⟨e, by omega⟩
      · exact Or.inl (by omega)

theorem be_inj {w n m : Nat} (hn : n < 256 ^ w) (hm : m < 256 ^ w)
    (e : be w n = be w m) : n = m := by
  have := congrArg unbe e
  rwa [unbe_be hn, unbe_be hm] at this

end Drsg
