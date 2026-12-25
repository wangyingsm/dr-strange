/-!
The fetch guard's address policy: `classify`, `classify_v4`, `classify_v6` and
`embedded_v4` in `crates/dr-strange-web/src/fetch/guard.rs`, which decide which
addresses the server may connect to when a client names a URL.

The model reads an address as the code does, v4 as four octets and v6 as eight
segments; the spec is numeric, a list of CIDR blocks. The claims: `classify_v4`
refuses exactly IANA's special-purpose v4 blocks (`v4_iff`); and `classify`
refuses a v6 address exactly where it lies in a special-purpose v6 block or
spells a refused v4 address in any of the six forms that carry one
(`v6_iff`), so no spelling of a refused v4 address gets through
(`every_spelling_refused`). Before this, the v4-translated spelling and
site-local space passed (`translated_and_site_local_passed`).
-/

namespace Drsg.Guard

/-- `classify_v4`, on the address's four octets. -/
def classifyV4 (a b c d : Nat) : Option String :=
  if a = 0 then some "an unspecified address"
  else if a = 127 then some "loopback"
  else if a = 10 ∨ (a = 172 ∧ 16 ≤ b ∧ b < 32) ∨ (a = 192 ∧ b = 168) then some "a private address"
  else if a = 169 ∧ b = 254 then some "link-local (cloud metadata lives here)"
  else if a = 255 ∧ b = 255 ∧ c = 255 ∧ d = 255 then some "broadcast"
  else if 224 ≤ a ∧ a < 240 then some "multicast"
  else if (a = 192 ∧ b = 0 ∧ c = 2) ∨ (a = 198 ∧ b = 51 ∧ c = 100) ∨ (a = 203 ∧ b = 0 ∧ c = 113) then
    some "documentation space"
  else if a = 100 ∧ 64 ≤ b ∧ b < 128 then some "shared address space (CGNAT)"
  else if a = 198 ∧ 18 ≤ b ∧ b < 20 then some "benchmarking space"
  else if a = 192 ∧ b = 0 ∧ c = 0 then some "IETF protocol assignments"
  else if 240 ≤ a then some "reserved space"
  else none

/-- A CIDR block: its first address and prefix length. -/
structure Block where
  base : Nat
  len : Nat

/-- An address of width `w` lies in a block. -/
def Block.has (w : Nat) (k : Block) (x : Nat) : Prop := x / 2 ^ (w - k.len) = k.base / 2 ^ (w - k.len)

/-- A dotted quad as its number. -/
def quad (a b c d : Nat) : Nat := ((a * 256 + b) * 256 + c) * 256 + d

/-- IANA's IPv4 special-purpose blocks the guard refuses. -/
def blocks4 : List Block :=
  [⟨quad 0 0 0 0, 8⟩, ⟨quad 127 0 0 0, 8⟩, ⟨quad 10 0 0 0, 8⟩, ⟨quad 172 16 0 0, 12⟩,
   ⟨quad 192 168 0 0, 16⟩, ⟨quad 169 254 0 0, 16⟩, ⟨quad 255 255 255 255, 32⟩, ⟨quad 224 0 0 0, 4⟩,
   ⟨quad 192 0 2 0, 24⟩, ⟨quad 198 51 100 0, 24⟩, ⟨quad 203 0 113 0, 24⟩, ⟨quad 100 64 0 0, 10⟩,
   ⟨quad 198 18 0 0, 15⟩, ⟨quad 192 0 0 0, 24⟩, ⟨quad 240 0 0 0, 4⟩]

/-- In one of `blocks4`. -/
def Refused4 (x : Nat) : Prop := ∃ k ∈ blocks4, k.has 32 x

/-- Octets: each below 256. -/
def Oct (a b c d : Nat) : Prop := a < 256 ∧ b < 256 ∧ c < 256 ∧ d < 256

/-- A quad's prefixes of each length the blocks use, as octet arithmetic. -/
theorem quad_div (a b c d : Nat) (h : Oct a b c d) :
    quad a b c d / 2 ^ 28 = a / 16 ∧ quad a b c d / 2 ^ 24 = a ∧
    quad a b c d / 2 ^ 22 = a * 4 + b / 64 ∧ quad a b c d / 2 ^ 20 = a * 16 + b / 16 ∧
    quad a b c d / 2 ^ 17 = a * 128 + b / 2 ∧ quad a b c d / 2 ^ 16 = a * 256 + b ∧
    quad a b c d / 2 ^ 8 = (a * 256 + b) * 256 + c := by
  obtain ⟨ha, hb, hc, hd⟩ := h
  simp only [quad, Nat.reducePow]
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩ <;> omega

/-- An `if` chain of `some`s is `some` exactly where one of its conditions holds. -/
theorem isSome_ite {α : Type} (p : Prop) [Decidable p] (x : α) (e : Option α) :
    (if p then some x else e).isSome = true ↔ p ∨ e.isSome = true := by
  split <;> simp_all

/-- The octets `classifyV4` refuses are exactly `blocks4`. -/
theorem v4_iff (a b c d : Nat) (h : Oct a b c d) :
    (classifyV4 a b c d).isSome ↔ Refused4 (quad a b c d) := by
  obtain ⟨e4, e8, e10, e12, e15, e16, e24⟩ := quad_div a b c d h
  simp only [Refused4, blocks4, List.mem_cons, List.mem_nil_iff, or_false, exists_eq_or_imp,
    exists_eq_left, Block.has, Nat.reduceSub, Nat.pow_zero, Nat.div_one, e4, e8, e10, e12, e15,
    e16, e24]
  simp only [quad, Nat.reducePow, Nat.reduceMul, Nat.reduceAdd, Nat.reduceDiv]
  obtain ⟨ha, hb, hc, hd⟩ := h
  clear e4 e8 e10 e12 e15 e16 e24
  simp only [classifyV4, isSome_ite, Option.isSome_none, Bool.false_eq_true, or_false, or_assoc]
  repeat' apply or_congr
  all_goals omega

/-- An IPv6 address as its eight 16-bit segments. -/
structure V6 where
  s0 : Nat
  s1 : Nat
  s2 : Nat
  s3 : Nat
  s4 : Nat
  s5 : Nat
  s6 : Nat
  s7 : Nat

/-- Each segment below 65536. -/
def V6.Ok (v : V6) : Prop :=
  v.s0 < 65536 ∧ v.s1 < 65536 ∧ v.s2 < 65536 ∧ v.s3 < 65536 ∧ v.s4 < 65536 ∧ v.s5 < 65536 ∧
    v.s6 < 65536 ∧ v.s7 < 65536

/-- The address as its 128-bit number. -/
def V6.num (v : V6) : Nat :=
  ((((((v.s0 * 65536 + v.s1) * 65536 + v.s2) * 65536 + v.s3) * 65536 + v.s4) * 65536 + v.s5) *
    65536 + v.s6) * 65536 + v.s7

/-- `embedded_v4`: the octets of the v4 address a v6 one carries, by the first
form it is spelled in. -/
def embedded (v : V6) : Option (Nat × Nat × Nat × Nat) :=
  let low := (v.s6 / 256, v.s6 % 256, v.s7 / 256, v.s7 % 256)
  if v.s0 = 0 ∧ v.s1 = 0 ∧ v.s2 = 0 ∧ v.s3 = 0 ∧ v.s4 = 0 ∧ v.s5 = 0xffff then some low
  else if v.s0 = 0 ∧ v.s1 = 0 ∧ v.s2 = 0 ∧ v.s3 = 0 ∧ v.s4 = 0xffff ∧ v.s5 = 0 then some low
  else if v.s0 = 0x64 ∧ v.s1 = 0xff9b ∧ v.s2 = 0 ∧ v.s3 = 0 ∧ v.s4 = 0 ∧ v.s5 = 0 then some low
  else if v.s0 = 0 ∧ v.s1 = 0 ∧ v.s2 = 0 ∧ v.s3 = 0 ∧ v.s4 = 0 ∧ v.s5 = 0 ∧ (v.s6 ≠ 0 ∨ v.s7 > 1) then
    some low
  else if v.s0 = 0x2002 then some (v.s1 / 256, v.s1 % 256, v.s2 / 256, v.s2 % 256)
  else if v.s0 = 0x2001 ∧ v.s1 = 0 then
    some (255 - v.s6 / 256, 255 - v.s6 % 256, 255 - v.s7 / 256, 255 - v.s7 % 256)
  else none

/-- `classify_v6`; a mask test `s & m == p` is read as the prefix it selects. -/
def classifyV6 (v : V6) : Option String :=
  if v.s0 = 0 ∧ v.s1 = 0 ∧ v.s2 = 0 ∧ v.s3 = 0 ∧ v.s4 = 0 ∧ v.s5 = 0 ∧ v.s6 = 0 ∧ v.s7 = 0 then
    some "an unspecified address"
  else if v.s0 = 0 ∧ v.s1 = 0 ∧ v.s2 = 0 ∧ v.s3 = 0 ∧ v.s4 = 0 ∧ v.s5 = 0 ∧ v.s6 = 0 ∧ v.s7 = 1 then
    some "loopback"
  else if v.s0 / 256 = 0xff then some "multicast"
  else if v.s0 / 512 = 0xfc00 / 512 then some "a unique-local address"
  else if v.s0 / 64 = 0xfe80 / 64 then some "link-local"
  else if v.s0 / 64 = 0xfec0 / 64 then some "a site-local address"
  else if v.s0 = 0x64 ∧ v.s1 = 0xff9b ∧ v.s2 = 1 then some "local-use NAT64 space"
  else if v.s0 = 0x2001 ∧ v.s1 = 0x0db8 then some "documentation space"
  else none

/-- `classify` of a v6 address: its embedded v4 address's reason first. -/
def classify6 (v : V6) : Option String :=
  match embedded v with
  | some (a, b, c, d) => (classifyV4 a b c d).or (classifyV6 v)
  | none => classifyV6 v

/-- IANA's IPv6 special-purpose blocks the guard refuses outright. -/
def blocks6 : List Block :=
  [⟨0, 128⟩, ⟨1, 128⟩, ⟨0xff00 * 2 ^ 112, 8⟩, ⟨0xfc00 * 2 ^ 112, 7⟩, ⟨0xfe80 * 2 ^ 112, 10⟩,
   ⟨0xfec0 * 2 ^ 112, 10⟩, ⟨((0x64 * 2 ^ 16 + 0xff9b) * 2 ^ 16 + 1) * 2 ^ 80, 48⟩,
   ⟨(0x2001 * 2 ^ 16 + 0x0db8) * 2 ^ 96, 32⟩]

/-- A way to spell a v4 address in v6: the block, and where the v4 address sits. -/
structure Form where
  block : Block
  get : Nat → Nat

/-- v4-mapped, v4-translated, NAT64, v4-compatible, 6to4 and Teredo (inverted). -/
def forms : List Form :=
  [⟨⟨0xffff * 2 ^ 32, 96⟩, (· % 2 ^ 32)⟩, ⟨⟨0xffff * 2 ^ 48, 96⟩, (· % 2 ^ 32)⟩,
   ⟨⟨(0x64 * 2 ^ 16 + 0xff9b) * 2 ^ 96, 96⟩, (· % 2 ^ 32)⟩, ⟨⟨0, 96⟩, (· % 2 ^ 32)⟩,
   ⟨⟨0x2002 * 2 ^ 112, 16⟩, fun x => x / 2 ^ 80 % 2 ^ 32⟩,
   ⟨⟨0x2001 * 2 ^ 112, 32⟩, fun x => 2 ^ 32 - 1 - x % 2 ^ 32⟩]

/-- In a v6 block, or spelling a refused v4 address in one of `forms`. -/
def Refused6 (x : Nat) : Prop :=
  (∃ k ∈ blocks6, k.has 128 x) ∨ ∃ f ∈ forms, f.block.has 128 x ∧ Refused4 (f.get x)

/-- An address's prefixes of each length the blocks use, as segment arithmetic. -/
theorem num_div (v : V6) (h : v.Ok) :
    v.num / 2 ^ 120 = v.s0 / 256 ∧ v.num / 2 ^ 121 = v.s0 / 512 ∧ v.num / 2 ^ 118 = v.s0 / 64 ∧
    v.num / 2 ^ 112 = v.s0 ∧ v.num / 2 ^ 96 = v.s0 * 65536 + v.s1 ∧
    v.num / 2 ^ 80 = (v.s0 * 65536 + v.s1) * 65536 + v.s2 ∧
    v.num / 2 ^ 32 = ((((v.s0 * 65536 + v.s1) * 65536 + v.s2) * 65536 + v.s3) * 65536 + v.s4) *
      65536 + v.s5 ∧
    v.num % 2 ^ 32 = quad (v.s6 / 256) (v.s6 % 256) (v.s7 / 256) (v.s7 % 256) ∧
    v.num / 2 ^ 80 % 2 ^ 32 = quad (v.s1 / 256) (v.s1 % 256) (v.s2 / 256) (v.s2 % 256) ∧
    2 ^ 32 - 1 - quad (v.s6 / 256) (v.s6 % 256) (v.s7 / 256) (v.s7 % 256) =
      quad (255 - v.s6 / 256) (255 - v.s6 % 256) (255 - v.s7 / 256) (255 - v.s7 % 256) := by
  obtain ⟨h0, h1, h2, h3, h4, h5, h6, h7⟩ := h
  simp only [V6.num, quad, Nat.reducePow]
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩ <;> omega

/-- The segments `classifyV6` refuses on their own are exactly `blocks6`. -/
theorem v6only_iff (v : V6) (h : v.Ok) :
    (classifyV6 v).isSome ↔ ∃ k ∈ blocks6, k.has 128 v.num := by
  obtain ⟨e120, e121, e118, e112, e96, e80, e32, -, -, -⟩ := num_div v h
  simp only [blocks6, List.mem_cons, List.mem_nil_iff, or_false, exists_eq_or_imp,
    exists_eq_left, Block.has, Nat.reduceSub, Nat.pow_zero, Nat.div_one, e120, e121, e118, e96,
    e80]
  simp only [Nat.reducePow, Nat.reduceMul, Nat.reduceAdd, Nat.reduceDiv]
  obtain ⟨h0, h1, h2, h3, h4, h5, h6, h7⟩ := h
  clear e120 e121 e118 e112 e96 e80 e32
  simp only [classifyV6, isSome_ite, Option.isSome_none, Bool.false_eq_true, or_false, V6.num]
  repeat' apply or_congr
  all_goals omega

/-- `classify6` refuses where the embedded v4 address is refused or the v6 rules refuse. -/
theorem classify6_isSome (v : V6) :
    (classify6 v).isSome ↔
      (∃ a b c d, embedded v = some (a, b, c, d) ∧ (classifyV4 a b c d).isSome) ∨
        (classifyV6 v).isSome := by
  unfold classify6
  split
  · rename_i a b c d he
    simp only [Option.isSome_or, Bool.or_eq_true]
    constructor
    · rintro (h | h)
      · exact Or.inl ⟨a, b, c, d, he, h⟩
      · exact Or.inr h
    · rintro (⟨a', b', c', d', he', h⟩ | h)
      · rw [he] at he'; cases he'; exact Or.inl h
      · exact Or.inr h
  · rename_i he
    simp [he]

/-- What `classify` refuses of a v6 address is exactly `Refused6`: the v6 blocks,
and a refused v4 address in any of the six spellings. -/
theorem v6_iff (v : V6) (h : v.Ok) : (classify6 v).isSome ↔ Refused6 v.num := by
  rw [classify6_isSome, v6only_iff v h]
  obtain ⟨e120, e121, e118, e112, e96, e80, e32, elow, e6to4, eter⟩ := num_div v h
  have hok := h
  obtain ⟨h0, h1, h2, h3, h4, h5, h6, h7⟩ := h
  have o6 : v.s6 / 256 < 256 ∧ v.s6 % 256 < 256 ∧ v.s7 / 256 < 256 ∧ v.s7 % 256 < 256 := by omega
  unfold Refused6
  simp only [forms, List.mem_cons, List.mem_nil_iff, or_false, exists_eq_or_imp, exists_eq_left,
    Block.has, Nat.reduceSub, e96, e112, e32, elow, e6to4, eter]
  simp only [Nat.reducePow, Nat.reduceMul, Nat.reduceAdd, Nat.reduceDiv]
  constructor
  · rintro (⟨a, b, c, d, he, hc⟩ | hb)
    · right
      unfold embedded at he
      simp only at he
      split at he
      · cases he; exact Or.inl ⟨by omega, (v4_iff _ _ _ _ (by unfold Oct; omega)).1 hc⟩
      split at he
      · cases he; exact Or.inr (Or.inl ⟨by omega, (v4_iff _ _ _ _ (by unfold Oct; omega)).1 hc⟩)
      split at he
      · cases he; exact Or.inr (Or.inr (Or.inl ⟨by omega, (v4_iff _ _ _ _ (by unfold Oct; omega)).1 hc⟩))
      split at he
      · cases he
        exact Or.inr (Or.inr (Or.inr (Or.inl ⟨by omega, (v4_iff _ _ _ _ (by unfold Oct; omega)).1 hc⟩)))
      split at he
      · cases he
        exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ⟨by omega, (v4_iff _ _ _ _ (by unfold Oct; omega)).1 hc⟩))))
      split at he
      · cases he
        exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr ⟨by omega, (v4_iff _ _ _ _ (by unfold Oct; omega)).1 hc⟩))))
      · cases he
    · exact Or.inl hb
  · rintro (hb | ⟨hm, hr⟩ | ⟨hm, hr⟩ | ⟨hm, hr⟩ | ⟨hm, hr⟩ | ⟨hm, hr⟩ | ⟨hm, hr⟩)
    · exact Or.inr hb
    all_goals by_cases hc : v.s6 = 0 ∧ v.s7 ≤ 1
    all_goals first
      | (left
         refine ⟨_, _, _, _, ?_, (v4_iff _ _ _ _ (by unfold Oct; omega)).2 hr⟩
         simp only [embedded]
         repeat' (first | rw [ite_eq_left (by omega)] | rw [ite_eq_right (by omega)])
         done)
      | (right
         simp only [blocks6, List.mem_cons, List.mem_nil_iff, or_false, exists_eq_or_imp,
           exists_eq_left, Nat.reduceSub, Nat.pow_zero, Nat.div_one]
         simp only [V6.num]
         omega)

/-- No spelling of a refused v4 address, in any form that carries one, is fetched. -/
theorem every_spelling_refused (v : V6) (h : v.Ok) (f : Form) (hf : f ∈ forms)
    (hb : f.block.has 128 v.num) (hr : Refused4 (f.get v.num)) : (classify6 v).isSome :=
  (v6_iff v h).2 (Or.inr ⟨f, hf, hb, hr⟩)

/-- `embedded_v4` before it read the v4-translated form: the forms are disjoint,
so dropping its branch is answering `None` there. -/
def embeddedOld (v : V6) : Option (Nat × Nat × Nat × Nat) :=
  if v.s0 = 0 ∧ v.s1 = 0 ∧ v.s2 = 0 ∧ v.s3 = 0 ∧ v.s4 = 0xffff ∧ v.s5 = 0 then none else embedded v

/-- `classify_v6` before it refused site-local space, likewise. -/
def classifyV6Old (v : V6) : Option String :=
  if v.s0 / 64 = 0xfec0 / 64 then none else classifyV6 v

/-- `classify` of a v6 address before the fix. -/
def classify6Old (v : V6) : Option String :=
  match embeddedOld v with
  | some (a, b, c, d) => (classifyV4 a b c d).or (classifyV6Old v)
  | none => classifyV6Old v

/-- Why both were added: `::ffff:0:127.0.0.1` is loopback and `fec0::1` is
site-local, both refused by the spec, and the guard let both through. -/
theorem translated_and_site_local_passed :
    classify6Old ⟨0, 0, 0, 0, 0xffff, 0, 0x7f00, 1⟩ = none ∧
      Refused6 (V6.num ⟨0, 0, 0, 0, 0xffff, 0, 0x7f00, 1⟩) ∧
    classify6Old ⟨0xfec0, 0, 0, 0, 0, 0, 0, 1⟩ = none ∧
      Refused6 (V6.num ⟨0xfec0, 0, 0, 0, 0, 0, 0, 1⟩) := by
  refine ⟨by decide, (v6_iff _ (by unfold V6.Ok; decide)).1 (by decide), by decide,
    (v6_iff _ (by unfold V6.Ok; decide)).1 (by decide)⟩

end Drsg.Guard
