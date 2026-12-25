import Drsg.Bytes

/-!
`prefix_successor` (`storage/engine.rs`): the exclusive end of a prefix scan.

Every prefix scan in the engine — a plane drop, `delete_prefix`, the node,
edge and label scans, the index and history listings — reads the range
`[prefix, prefix_successor(prefix))`, and is correct only if that range holds
exactly the keys that start with `prefix`. `scan_range_iff_prefix` proves it.
-/

namespace Drsg

/-- `lexLt` or equal. -/
def lexLe (xs ys : List Nat) : Prop := xs = ys ∨ lexLt xs ys

/-- The model of `prefix_successor`: drop the trailing `0xFF` bytes and bump the
last byte left, or `none` when every byte is `0xFF`. Written from the left, so
it recurses on the tail; `succ_trailing` checks the shape against the Rust. -/
def succ : List Nat → Option (List Nat)
  | [] => none
  | a :: rest =>
    match succ rest with
    | some e => some (a :: e)
    | none => if a < 255 then some [a + 1] else none

/-- A key is below the scan's end: always, when there is no end. -/
def belowEnd : Option (List Nat) → List Nat → Prop
  | none, _ => True
  | some e, k => lexLt k e

theorem lexLe_nil (k : List Nat) : lexLe [] k := by
  cases k with
  | nil => exact Or.inl rfl
  | cons => exact Or.inr trivial

theorem not_lexLe_cons_nil (a : Nat) (r : List Nat) : ¬ lexLe (a :: r) [] := by
  simp [lexLe, lexLt]

theorem lexLe_cons (a c : Nat) (r ks : List Nat) :
    lexLe (a :: r) (c :: ks) ↔ a < c ∨ (a = c ∧ lexLe r ks) := by
  simp only [lexLe, lexLt, List.cons.injEq]
  constructor
  · rintro (⟨rfl, rfl⟩ | h | ⟨rfl, h⟩)
    · exact Or.inr ⟨rfl, Or.inl rfl⟩
    · exact Or.inl h
    · exact Or.inr ⟨rfl, Or.inr h⟩
  · rintro (h | ⟨rfl, rfl | h⟩)
    · exact Or.inr (Or.inl h)
    · exact Or.inl ⟨rfl, rfl⟩
    · exact Or.inr (Or.inr ⟨rfl, h⟩)

/-- The scan `[p, succ p)` holds exactly the keys that begin with `p`. -/
theorem scan_range_iff_prefix (p : List Nat) {k : List Nat} (hk : Bytes.ok k) :
    (lexLe p k ∧ belowEnd (succ p) k) ↔ p <+: k := by
  induction p generalizing k with
  | nil => simp [lexLe_nil, belowEnd, succ]
  | cons a r ih =>
    cases k with
    | nil => simp [not_lexLe_cons_nil]
    | cons c ks =>
      have hks : Bytes.ok ks := fun b hb => hk b (by simp [hb])
      have hc : c < 256 := hk c (by simp)
      have ih' := ih hks
      rw [List.cons_prefix_cons, lexLe_cons]
      simp only [succ]
      split
      · next e he =>
        rw [he] at ih'
        simp only [belowEnd, lexLt] at ih' ⊢
        constructor
        · rintro ⟨h1 | ⟨rfl, h1⟩, h2 | ⟨h3, h4⟩⟩ <;> try omega
          exact ⟨rfl, ih'.1 ⟨h1, h4⟩⟩
        · rintro ⟨rfl, h⟩
          have := ih'.2 h
          exact ⟨Or.inr ⟨rfl, this.1⟩, Or.inr ⟨rfl, this.2⟩⟩
      · next he =>
        rw [he] at ih'
        simp only [belowEnd, and_true] at ih'
        split
        · simp only [belowEnd, lexLt]
          constructor
          · rintro ⟨h1 | ⟨rfl, h1⟩, h2 | ⟨_, h4⟩⟩ <;>
              first
              | omega
              | exact ⟨rfl, ih'.1 ‹lexLe r ks›⟩
              | (cases ks <;> simp [lexLt] at *)
          · rintro ⟨rfl, h⟩
            exact ⟨Or.inr ⟨rfl, ih'.2 h⟩, Or.inl (by omega)⟩
        · simp only [belowEnd, and_true]
          constructor
          · rintro (h1 | ⟨rfl, h1⟩)
            · omega
            · exact ⟨rfl, ih'.1 h1⟩
          · rintro ⟨rfl, h⟩
            exact Or.inr ⟨rfl, ih'.2 h⟩

end Drsg
