/-!
JSON written with sorted keys: `sorted_json` in
`crates/dr-strange-replay/src/canon.rs`, the form in which a tool's input, a
tool's definition and any part no reader models enter a replay key.

The claim: two values are written alike exactly when they are the same but for
the order of their objects' keys (`sorted_exact`). One way, a client that
builds an object in another order still finds its recording. The other, two
calls whose inputs differ anywhere never share a key.

Both halves of the writer are needed. Unsorted, one object is written two ways
(`unsorted_differ`); unescaped, two values are written one way
(`unescaped_collide`).
-/

namespace Drsg.Json

/-- A string's characters. -/
abbrev Str := List Char

/-- A JSON value. A number is the text it is written as, and an object its pairs
in the order the map holds them. -/
inductive Value where
  | null
  | bool (b : Bool)
  | num (token : Str)
  | str (s : Str)
  | arr (items : List Value)
  | obj (pairs : List (Str × Value))
  deriving Inhabited

/-! ## The code -/

/-- A hex digit, lowercase. -/
def hexDigit (n : Nat) : Char := Char.ofNat (if n < 10 then 48 + n else 87 + n)

/-- One character inside a string, as `serde_json` writes it. -/
def esc (c : Char) : Str :=
  if c = '"' then ['\\', '"']
  else if c = '\\' then ['\\', '\\']
  else if c = '\x08' then ['\\', 'b']
  else if c = '\x09' then ['\\', 't']
  else if c = '\x0a' then ['\\', 'n']
  else if c = '\x0c' then ['\\', 'f']
  else if c = '\x0d' then ['\\', 'r']
  else if c.toNat < 32 then
    ['\\', 'u', '0', '0', hexDigit (c.toNat / 16), hexDigit (c.toNat % 16)]
  else [c]

/-- A string with its quotes. -/
def quoted (s : Str) : Str := '"' :: (s.flatMap esc ++ ['"'])

/-- The comma before every item but the first. -/
def comma (first : Bool) : Str := if first then [] else [',']

mutual

/-- `write_sorted`, once the pairs are in order. -/
def write : Value → Str
  | .null => ['n', 'u', 'l', 'l']
  | .bool true => ['t', 'r', 'u', 'e']
  | .bool false => ['f', 'a', 'l', 's', 'e']
  | .num t => t
  | .str s => quoted s
  | .arr xs => '[' :: (writeItems true xs ++ [']'])
  | .obj ps => '{' :: (writePairs true ps ++ ['}'])

/-- An array's items. -/
def writeItems : Bool → List Value → Str
  | _, [] => []
  | first, x :: xs => comma first ++ (write x ++ writeItems false xs)

/-- An object's pairs. -/
def writePairs : Bool → List (Str × Value) → Str
  | _, [] => []
  | first, (k, x) :: ps => comma first ++ (quoted k ++ ':' :: (write x ++ writePairs false ps))

end

/-- Whether a pair's key comes no later than another's. -/
def keyLe (p q : Str × Value) : Bool := decide (p.1 ≤ q.1)

mutual

/-- Every object's pairs by key: `keys.sort()`, at every depth. -/
def sort : Value → Value
  | .arr xs => .arr (sortItems xs)
  | .obj ps => .obj ((sortPairs ps).mergeSort keyLe)
  | .null => .null
  | .bool b => .bool b
  | .num t => .num t
  | .str s => .str s

/-- `sort` on each item. -/
def sortItems : List Value → List Value
  | [] => []
  | x :: xs => sort x :: sortItems xs

/-- `sort` on each pair's value. -/
def sortPairs : List (Str × Value) → List (Str × Value)
  | [] => []
  | (k, x) :: ps => (k, sort x) :: sortPairs ps

end

/-- `sorted_json`. -/
def sortedJson (v : Value) : Str := write (sort v)

/-! ## The claim -/

/-- The same value but for the order of its objects' keys, at any depth: what
swapping pairs, anywhere in it, leads to. -/
inductive Same : Value → Value → Prop where
  | refl (v) : Same v v
  | symm {v w} : Same v w → Same w v
  | trans {u v w} : Same u v → Same v w → Same u w
  | reorder {ps qs} : ps.Perm qs → Same (.obj ps) (.obj qs)
  | item {v w} (before after) : Same v w →
      Same (.arr (before ++ v :: after)) (.arr (before ++ w :: after))
  | pair {v w} (before after k) : Same v w →
      Same (.obj (before ++ (k, v) :: after)) (.obj (before ++ (k, w) :: after))

/-- A character a number is written with. -/
def numChar (c : Char) : Bool :=
  c.isDigit || c == '-' || c == '+' || c == '.' || c == 'e' || c == 'E'

mutual

/-- A value `serde_json` holds: numbers written in a number's characters, and no
key twice in one object. -/
def Valid : Value → Prop
  | .num t => t ≠ [] ∧ ∀ c ∈ t, numChar c = true
  | .arr xs => ValidItems xs
  | .obj ps => (ps.map Prod.fst).Nodup ∧ ValidPairs ps
  | .null => True
  | .bool _ => True
  | .str _ => True

/-- `Valid` for each item. -/
def ValidItems : List Value → Prop
  | [] => True
  | x :: xs => Valid x ∧ ValidItems xs

/-- `Valid` for each pair's value. -/
def ValidPairs : List (Str × Value) → Prop
  | [] => True
  | p :: ps => Valid p.2 ∧ ValidPairs ps

end

/-! ## A string reads back -/

/-- The value of a hex digit. -/
def hexValue (c : Char) : Nat := if c.toNat < 58 then c.toNat - 48 else c.toNat - 87

/-- One character read back, and what follows it. -/
def unesc : Str → Option (Char × Str)
  | '\\' :: 'u' :: _ :: _ :: a :: b :: r => some (Char.ofNat (hexValue a * 16 + hexValue b), r)
  | '\\' :: 'b' :: r => some ('\x08', r)
  | '\\' :: 't' :: r => some ('\x09', r)
  | '\\' :: 'n' :: r => some ('\x0a', r)
  | '\\' :: 'f' :: r => some ('\x0c', r)
  | '\\' :: 'r' :: r => some ('\x0d', r)
  | '\\' :: c :: r => some (c, r)
  | c :: r => some (c, r)
  | [] => none

theorem hex_back : ∀ n : Fin 32,
    hexValue (hexDigit (n.val / 16)) * 16 + hexValue (hexDigit (n.val % 16)) = n.val := by decide

theorem unesc_esc (c : Char) (r : Str) : unesc (esc c ++ r) = some (c, r) := by
  unfold esc
  split
  · next h => subst h; rfl
  split
  · next h => subst h; rfl
  split
  · next h => subst h; rfl
  split
  · next h => subst h; rfl
  split
  · next h => subst h; rfl
  split
  · next h => subst h; rfl
  split
  · next h => subst h; rfl
  split
  · next h =>
    have := hex_back ⟨c.toNat, h⟩
    simp only at this
    simp [unesc, this, Char.ofNat_toNat]
  · next h _ _ _ _ _ _ =>
    simp only [List.cons_append, List.nil_append]
    unfold unesc
    split <;> simp_all

theorem esc_head (c : Char) (r : Str) : (esc c ++ r).head? ≠ some '"' := by
  unfold esc
  repeat' split
  all_goals simp_all

theorem quoted_append {a b : Str} {r s : Str} (h : quoted a ++ r = quoted b ++ s) :
    a = b ∧ r = s := by
  simp only [quoted, List.cons_append, List.cons.injEq, true_and, List.append_assoc,
    List.nil_append] at h
  induction a generalizing b with
  | nil => cases b with
    | nil => simpa using h
    | cons d b =>
      have := esc_head d (b.flatMap esc ++ '"' :: s)
      simp only [List.flatMap_cons, List.append_assoc] at h
      rw [← h] at this
      simp at this
  | cons c a ih => cases b with
    | nil =>
      have := esc_head c (a.flatMap esc ++ '"' :: r)
      simp only [List.flatMap_cons, List.append_assoc] at h
      rw [h] at this
      simp at this
    | cons d b =>
      simp only [List.flatMap_cons, List.append_assoc] at h
      have h1 := unesc_esc c (a.flatMap esc ++ '"' :: r)
      rw [h, unesc_esc] at h1
      simp only [Option.some.injEq, Prod.mk.injEq] at h1
      have ⟨h2, h3⟩ := ih h1.2.symm
      exact ⟨by rw [h1.1, h2], h3⟩

/-! ## A value reads back -/

/-- What follows a value never goes on with a number's characters. -/
def Ends (r : Str) : Prop := ∀ c, r.head? = some c → numChar c = false

theorem num_append {t u r s : Str} (ht : ∀ c ∈ t, numChar c = true) (hu : ∀ c ∈ u, numChar c = true)
    (hr : Ends r) (hs : Ends s) (h : t ++ r = u ++ s) : t = u ∧ r = s := by
  have stop : ∀ {r : Str}, Ends r → r.takeWhile numChar = [] := by
    intro r hr
    cases r with
    | nil => rfl
    | cons c r => simp [hr c rfl]
  have h1 := congrArg (List.takeWhile numChar) h
  rw [List.takeWhile_append_of_pos ht, List.takeWhile_append_of_pos hu, stop hr, stop hs] at h1
  simp only [List.append_nil] at h1
  subst h1
  exact ⟨rfl, List.append_cancel_left h⟩

/-- The kind of value a first character begins. -/
def kind (c : Char) : Nat :=
  if numChar c then 1 else if c = 'n' then 2 else if c = 't' then 3 else if c = 'f' then 4
  else if c = '"' then 5 else if c = '[' then 6 else if c = '{' then 7 else 0

/-- The kind of a value. -/
def Value.kind : Value → Nat
  | .num _ => 1 | .null => 2 | .bool true => 3 | .bool false => 4 | .str _ => 5
  | .arr _ => 6 | .obj _ => 7

theorem write_head {v : Value} (hv : Valid v) :
    ∃ c r, write v = c :: r ∧ kind c = v.kind := by
  cases v with
  | num t =>
    cases t with
    | nil => simp [Valid] at hv
    | cons c t =>
      simp only [Valid] at hv
      exact ⟨c, t, by simp [write], by simp [kind, Value.kind, hv.2 c (by simp)]⟩
  | bool b => cases b <;> exact ⟨_, _, by rw [write], by decide⟩
  | null => exact ⟨_, _, by rw [write], by decide⟩
  | str s => exact ⟨_, _, by rw [write, quoted], by simp only [Value.kind]; decide⟩
  | arr xs => exact ⟨_, _, by rw [write], by simp only [Value.kind]; decide⟩
  | obj ps => exact ⟨_, _, by rw [write], by simp only [Value.kind]; decide⟩

theorem kind_pos (v : Value) : v.kind ≠ 0 := by
  cases v with
  | bool b => cases b <;> simp [Value.kind]
  | _ => simp [Value.kind]

theorem write_kind {v w : Value} (hv : Valid v) (hw : Valid w) {r s : Str}
    (h : write v ++ r = write w ++ s) : v.kind = w.kind := by
  have ⟨c, r', h1, h2⟩ := write_head hv
  have ⟨d, s', h3, h4⟩ := write_head hw
  rw [h1, h3] at h
  simp only [List.cons_append, List.cons.injEq] at h
  rw [← h2, ← h4, h.1]

/-- No value begins as a list's end does. -/
theorem write_not {v : Value} (hv : Valid v) {c : Char} (hc : kind c = 0) {r s : Str}
    (h : write v ++ r = c :: s) : False := by
  have ⟨d, r', h1, h2⟩ := write_head hv
  rw [h1] at h
  simp only [List.cons_append, List.cons.injEq] at h
  rw [h.1, hc] at h2
  exact kind_pos v h2.symm

theorem ends_items (xs : List Value) (r : Str) : Ends (writeItems false xs ++ ']' :: r) := by
  intro c h
  cases xs <;> simp [writeItems, comma] at h <;> subst h <;> decide

theorem ends_pairs (ps : List (Str × Value)) (r : Str) :
    Ends (writePairs false ps ++ '}' :: r) := by
  intro c h
  rcases ps with _ | ⟨⟨k, x⟩, ps⟩ <;> simp [writePairs, comma] at h <;> subst h <;> decide

mutual

/-- A value's text ends where the value does. -/
theorem write_append (v w : Value) (hv : Valid v) (hw : Valid w) (r s : Str) (hr : Ends r)
    (hs : Ends s) (h : write v ++ r = write w ++ s) : v = w ∧ r = s := by
  have hk := write_kind hv hw h
  match v, w with
  | .null, w =>
    cases w <;> try (simp [Value.kind] at hk; done)
    · exact ⟨rfl, by simpa [write] using h⟩
    · rename_i b; cases b <;> simp [Value.kind] at hk
  | .bool a, w =>
    cases w <;> try (cases a <;> simp [Value.kind] at hk; done)
    rename_i b
    cases a <;> cases b <;> simp [Value.kind] at hk
    · exact ⟨rfl, by simpa [write] using h⟩
    · exact ⟨rfl, by simpa [write] using h⟩
  | .num t, w =>
    cases w <;> try (simp [Value.kind] at hk; done)
    · rename_i b; cases b <;> simp [Value.kind] at hk
    · simp only [write] at h
      simp only [Valid] at hv hw
      have ⟨h1, h2⟩ := num_append hv.2 hw.2 hr hs h
      exact ⟨by rw [h1], h2⟩
  | .str a, w =>
    cases w <;> try (simp [Value.kind] at hk; done)
    · rename_i b; cases b <;> simp [Value.kind] at hk
    · simp only [write] at h
      have ⟨h1, h2⟩ := quoted_append h
      exact ⟨by rw [h1], h2⟩
  | .arr xs, w =>
    cases w <;> try (simp [Value.kind] at hk; done)
    · rename_i b; cases b <;> simp [Value.kind] at hk
    · rename_i ys
      simp only [write, List.cons_append, List.cons.injEq, true_and, List.append_assoc,
        List.nil_append] at h
      simp only [Valid] at hv hw
      have ⟨h1, h2⟩ := items_append true xs ys hv hw r s h
      exact ⟨by rw [h1], h2⟩
  | .obj ps, w =>
    cases w <;> try (simp [Value.kind] at hk; done)
    · rename_i b; cases b <;> simp [Value.kind] at hk
    · rename_i qs
      simp only [write, List.cons_append, List.cons.injEq, true_and, List.append_assoc,
        List.nil_append] at h
      simp only [Valid] at hv hw
      have ⟨h1, h2⟩ := pairs_append true ps qs hv.2 hw.2 r s h
      exact ⟨by rw [h1], h2⟩

theorem items_append (first : Bool) (xs ys : List Value) (hx : ValidItems xs) (hy : ValidItems ys)
    (r s : Str) (h : writeItems first xs ++ ']' :: r = writeItems first ys ++ ']' :: s) :
    xs = ys ∧ r = s := by
  match xs, ys with
  | [], [] => exact ⟨rfl, by simpa [writeItems] using h⟩
  | [], y :: ys =>
    simp only [ValidItems] at hy
    cases first <;> simp only [writeItems, comma, List.nil_append, List.append_assoc,
      Bool.false_eq_true, ite_true, ite_false] at h
    · simp at h
    · exact (write_not hy.1 (by decide) h.symm).elim
  | x :: xs, [] =>
    simp only [ValidItems] at hx
    cases first <;> simp only [writeItems, comma, List.nil_append, List.append_assoc,
      Bool.false_eq_true, ite_true, ite_false] at h
    · simp at h
    · exact (write_not hx.1 (by decide) h).elim
  | x :: xs, y :: ys =>
    simp only [ValidItems] at hx hy
    simp only [writeItems, List.append_assoc, List.append_cancel_left_eq] at h
    have ⟨h1, h⟩ := write_append x y hx.1 hy.1 _ _ (ends_items xs r) (ends_items ys s) h
    have ⟨h2, h⟩ := items_append false xs ys hx.2 hy.2 r s h
    exact ⟨by rw [h1, h2], h⟩

theorem pairs_append (first : Bool) (ps qs : List (Str × Value)) (hp : ValidPairs ps)
    (hq : ValidPairs qs) (r s : Str)
    (h : writePairs first ps ++ '}' :: r = writePairs first qs ++ '}' :: s) :
    ps = qs ∧ r = s := by
  match ps, qs with
  | [], [] => exact ⟨rfl, by simpa [writePairs] using h⟩
  | [], (k, y) :: qs => cases first <;> simp [writePairs, comma, quoted] at h
  | (k, x) :: ps, [] => cases first <;> simp [writePairs, comma, quoted] at h
  | (k, x) :: ps, (l, y) :: qs =>
    simp only [ValidPairs] at hp hq
    simp only [writePairs, List.append_assoc, List.append_cancel_left_eq, List.cons_append] at h
    have ⟨h1, h⟩ := quoted_append h
    simp only [List.cons.injEq, true_and] at h
    have ⟨h2, h⟩ := write_append x y hp.1 hq.1 _ _ (ends_pairs ps r) (ends_pairs qs s) h
    have ⟨h3, h⟩ := pairs_append false ps qs hp.2 hq.2 r s h
    exact ⟨by rw [h1, h2, h3], h⟩

end

theorem write_inj {v w : Value} (hv : Valid v) (hw : Valid w) (h : write v = write w) : v = w :=
  (write_append v w hv hw [] [] (by simp [Ends]) (by simp [Ends]) (by simpa using h)).1

/-! ## Sorting changes only the order -/

theorem validItems_iff (xs : List Value) : ValidItems xs ↔ ∀ x ∈ xs, Valid x := by
  induction xs with
  | nil => simp [ValidItems]
  | cons x xs ih => simp [ValidItems, ih]

theorem validPairs_iff (ps : List (Str × Value)) : ValidPairs ps ↔ ∀ p ∈ ps, Valid p.2 := by
  induction ps with
  | nil => simp [ValidPairs]
  | cons p ps ih => simp only [ValidPairs, ih, List.mem_cons, forall_eq_or_imp]

theorem sortItems_map (xs : List Value) : sortItems xs = xs.map sort := by
  induction xs with
  | nil => simp [sortItems]
  | cons x xs ih => simp [sortItems, ih]

theorem sortPairs_map (ps : List (Str × Value)) :
    sortPairs ps = ps.map fun p => (p.1, sort p.2) := by
  induction ps with
  | nil => simp [sortPairs]
  | cons p ps ih => simp [sortPairs, ih]

theorem same_items {xs ys : List Value} (before : List Value) (hl : xs.length = ys.length)
    (h : ∀ p ∈ xs.zip ys, Same p.1 p.2) : Same (.arr (before ++ xs)) (.arr (before ++ ys)) := by
  induction xs generalizing ys before with
  | nil => cases ys with
    | nil => exact .refl _
    | cons => simp at hl
  | cons x xs ih => cases ys with
    | nil => simp at hl
    | cons y ys =>
      refine .trans (.item before xs (h (x, y) (by simp))) ?_
      have := ih (before ++ [y]) (by simpa using hl) (fun p hp => h p (by simp [hp]))
      simpa using this

theorem same_pairs (f : Value → Value) (before ps : List (Str × Value))
    (h : ∀ p ∈ ps, Same p.2 (f p.2)) :
    Same (.obj (before ++ ps)) (.obj (before ++ ps.map fun p => (p.1, f p.2))) := by
  induction ps generalizing before with
  | nil => exact .refl _
  | cons p ps ih =>
    refine .trans (.pair before ps p.1 (h p (by simp))) ?_
    have := ih (before ++ [(p.1, f p.2)]) (fun q hq => h q (by simp [hq]))
    simpa using this

mutual

theorem same_sort (v : Value) : Same v (sort v) := by
  match v with
  | .null => simp only [sort]; exact .refl _
  | .bool _ => simp only [sort]; exact .refl _
  | .num _ => simp only [sort]; exact .refl _
  | .str _ => simp only [sort]; exact .refl _
  | .arr xs =>
    simp only [sort, sortItems_map]
    have := same_items (xs := xs) (ys := xs.map sort) [] (by simp) (by
      intro p hp
      have hx := same_sort_items xs
      rw [List.zip_map_right] at hp
      simp only [List.mem_map, List.zip, List.zipWith_self, Prod.exists] at hp
      grind)
    simpa using this
  | .obj ps =>
    simp only [sort, sortPairs_map]
    have := same_pairs sort [] ps (same_sort_pairs ps)
    exact .trans (by simpa using this) (.reorder (List.mergeSort_perm _ _).symm)

theorem same_sort_items (xs : List Value) : ∀ x ∈ xs, Same x (sort x) := by
  match xs with
  | [] => simp
  | x :: xs =>
    intro y hy
    rcases List.mem_cons.mp hy with h | h
    · rw [h]; exact same_sort x
    · exact same_sort_items xs y h

theorem same_sort_pairs (ps : List (Str × Value)) : ∀ p ∈ ps, Same p.2 (sort p.2) := by
  match ps with
  | [] => simp
  | (k, x) :: ps =>
    intro q hq
    rcases List.mem_cons.mp hq with h | h
    · rw [h]; exact same_sort x
    · exact same_sort_pairs ps q h

end

theorem same_valid {v w : Value} (h : Same v w) : Valid v ↔ Valid w := by
  induction h with
  | refl => exact Iff.rfl
  | symm _ ih => exact ih.symm
  | trans _ _ h1 h2 => exact h1.trans h2
  | reorder h =>
    simp only [Valid, validPairs_iff, (h.map Prod.fst).nodup_iff, h.mem_iff]
  | item before after _ ih =>
    simp only [Valid, validItems_iff, List.mem_append, List.mem_cons]
    grind
  | pair before after k _ ih =>
    have h : ∀ x, Valid (.obj (before ++ (k, x) :: after)) ↔
        ((before.map Prod.fst ++ k :: after.map Prod.fst).Nodup ∧
          ValidPairs before ∧ ValidPairs after) ∧ Valid x := by
      intro x
      simp only [Valid, validPairs_iff, List.map_append, List.map_cons, List.forall_mem_append,
        List.forall_mem_cons]
      exact ⟨fun ⟨h1, h2, h3, h4⟩ => ⟨⟨h1, h2, h4⟩, h3⟩, fun ⟨⟨h1, h2, h4⟩, h3⟩ => ⟨h1, h2, h3, h4⟩⟩
    rw [h, h, ih]

theorem sort_reorder {ps qs : List (Str × Value)} (h : ps.Perm qs)
    (hn : (ps.map Prod.fst).Nodup) : ps.mergeSort keyLe = qs.mergeSort keyLe := by
  have sorted : ∀ l : List (Str × Value), (l.mergeSort keyLe).Pairwise (fun a b => a.1 ≤ b.1) := by
    intro l
    have := List.pairwise_mergeSort (le := keyLe)
      (fun a b c h1 h2 => by
        simp only [keyLe, decide_eq_true_eq] at *
        exact List.le_trans h1 h2)
      (fun a b => by
        simp only [keyLe, Bool.or_eq_true, decide_eq_true_eq]
        exact List.le_total _ _) l
    simpa [keyLe] using this
  refine List.Perm.eq_of_pairwise ?_ (sorted ps) (sorted qs)
    ((List.mergeSort_perm _ _).trans (h.trans (List.mergeSort_perm _ _).symm))
  intro a b ha hb h1 h2
  replace ha := (List.mergeSort_perm _ _).mem_iff.mp ha
  replace hb := h.mem_iff.mpr ((List.mergeSort_perm _ _).mem_iff.mp hb)
  have hk : a.1 = b.1 := List.le_antisymm h1 h2
  clear h h1 h2 sorted
  induction ps with
  | nil => simp at ha
  | cons p ps ih =>
    simp only [List.map_cons, List.nodup_cons, List.mem_map, not_exists, not_and] at hn
    rcases List.mem_cons.mp ha with rfl | ha' <;> rcases List.mem_cons.mp hb with rfl | hb'
    · rfl
    · exact (hn.1 b hb' hk.symm).elim
    · exact (hn.1 a ha' hk).elim
    · exact ih hn.2 ha' hb'

theorem sort_same {v w : Value} (h : Same v w) (hv : Valid v) : sort v = sort w := by
  induction h with
  | refl => rfl
  | symm h ih => exact (ih ((same_valid h).mpr hv)).symm
  | trans h1 _ ih1 ih2 => exact (ih1 hv).trans (ih2 ((same_valid h1).mp hv))
  | reorder h =>
    simp only [Valid] at hv
    simp only [sort, sortPairs_map, Value.obj.injEq]
    refine sort_reorder (h.map _) ?_
    simpa [List.map_map, Function.comp_def] using hv.1
  | item before after _ ih =>
    simp only [Valid, validItems_iff] at hv
    simp [sort, sortItems_map, ih (hv _ (by simp))]
  | pair before after k _ ih =>
    simp only [Valid, validPairs_iff] at hv
    simp [sort, sortPairs_map, ih (hv.2 (k, _) (by simp))]

/-- Two values are written alike exactly when they are the same but for the
order of their objects' keys. -/
theorem sorted_exact {v w : Value} (hv : Valid v) (hw : Valid w) :
    sortedJson v = sortedJson w ↔ Same v w := by
  constructor
  · intro h
    have := write_inj ((same_valid (same_sort v)).mp hv) ((same_valid (same_sort w)).mp hw) h
    exact .trans (same_sort v) (this ▸ .symm (same_sort w))
  · intro h
    rw [sortedJson, sortedJson, sort_same h hv]

/-! ## Why both halves -/

/-- Written in the order its map holds them, one object has two texts. -/
theorem unsorted_differ :
    write (.obj [(['a'], .null), (['b'], .null)]) ≠ write (.obj [(['b'], .null), (['a'], .null)]) := by
  simp [write, writePairs, comma, quoted, esc]

/-- A string's quotes without its escapes. -/
def bare (s : Str) : Str := '"' :: (s ++ ['"'])

/-- Without escapes, the strings `a` and `b` of one array are written as the one
string `a","b`. -/
theorem unescaped_collide :
    '[' :: (bare ['a'] ++ ',' :: bare ['b'] ++ [']']) =
      '[' :: (bare ['a', '"', ',', '"', 'b'] ++ [']']) := by decide

end Drsg.Json
