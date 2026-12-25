import Drsg.Bytes

/-!
What a replay key covers: `NodeKey::of`, `NodeKey::child` and
`CallIds::position` in `crates/dr-strange-replay/src/canon.rs`. A recorded
answer is found by the key of the conversation before it, each message's key
hashing its parent's key and the message, so two conversations that shared a
key would be served each other's answers.

The claim has two halves. The bytes hashed read back as one message under one
parent only (`message_exact`), so two conversations with one key are the same
conversation, unless the hash itself gave two of the inputs they hashed one
digest (`conversation_exact`). And a tool call's id, which differs in every run,
is replaced by a number that keeps exactly which calls and results share an id
(`positions_iff`).

Tags alone would not do: without lengths, two texts read as one
(`tags_alone_collide`).
-/

namespace Drsg.Canon

/-- A byte string. -/
abbrev Bytes := List Nat

/-! ## The code -/

/-- `n` as `w` little-endian bytes. -/
def le : Nat → Nat → Bytes
  | 0, _ => []
  | w + 1, n => n % 256 :: le w (n / 256)

/-- `Encoder::count`. -/
def count (n : Nat) : Bytes := le 8 n

/-- `Encoder::field`. -/
def field (b : Bytes) : Bytes := count b.length ++ b

/-- `Role`. -/
inductive Role where
  | system | user | assistant | tool
  deriving DecidableEq

/-- `Role::as_str`, as bytes. -/
def Role.name : Role → Bytes
  | .system => [115, 121, 115, 116, 101, 109]
  | .user => [117, 115, 101, 114]
  | .assistant => [97, 115, 115, 105, 115, 116, 97, 110, 116]
  | .tool => [116, 111, 111, 108]

/-- `Block`, as its key sees it: `Media` and `Other` are both a `part`, a kind
and a value, so that a run recorded before media was read still matches. -/
inductive Block where
  | text (text : Bytes)
  | use (call name input : Bytes)
  | result (call : Bytes) (error : Bool) (content : Bytes) (media : List (Bytes × Bytes))
  | part (kind value : Bytes)
  deriving DecidableEq

/-- `Message`. -/
structure Message where
  role : Role
  blocks : List Block
  deriving DecidableEq

/-- One media part of a tool result. -/
def encPair (p : Bytes × Bytes) : Bytes := field p.1 ++ field p.2

/-- A tool result's media, written only when there is some. -/
def encMedia : List (Bytes × Bytes) → Bytes
  | [] => []
  | m :: ms => 77 :: (count (m :: ms).length ++ (m :: ms).flatMap encPair)

/-- `Block::encode`. -/
def encBlock : Block → Bytes
  | .text t => 84 :: field t
  | .use c n i => 85 :: (field c ++ (field n ++ field i))
  | .result c e t ms => 82 :: (field c ++ (e.toNat :: (field t ++ encMedia ms)))
  | .part k v => 79 :: (field k ++ field v)

/-- `Message::encode`. -/
def encMessage (m : Message) : Bytes :=
  field m.role.name ++ (count m.blocks.length ++ m.blocks.flatMap encBlock)

/-- What `NodeKey::child` hashes. -/
def childInput (parent : Bytes) (m : Message) : Bytes := field parent ++ encMessage m

/-- What `NodeKey::of` hashes. -/
def ofInput (parts : List Bytes) : Bytes := count parts.length ++ parts.flatMap field

/-- The digest a key keeps: 24 hex digits of anything. -/
structure Hash where
  digest : Bytes → Bytes
  length : ∀ x, (digest x).length = 24

/-- `NodeKey::of`. -/
def ofKey (H : Hash) (kind : Bytes) (parts : List Bytes) : Bytes :=
  kind ++ 58 :: H.digest (ofInput parts)

/-- `NodeKey::child`: `msg:` and a digest. -/
def childKey (H : Hash) (parent : Bytes) (m : Message) : Bytes :=
  [109, 115, 103, 58] ++ H.digest (childInput parent m)

/-- `env`. -/
def envKind : Bytes := [101, 110, 118]

/-- The key of a conversation, its newest message first, begun in the
environment `env` identifies. -/
def convKey (H : Hash) (env : List Bytes) : List Message → Bytes
  | [] => ofKey H envKind env
  | m :: ms => childKey H (convKey H env ms) m

/-- Everything hashed on the way to that key. -/
def hashed (H : Hash) (env : List Bytes) : List Message → List Bytes
  | [] => [ofInput env]
  | m :: ms => childInput (convKey H env ms) m :: hashed H env ms

/-- `CallIds::position` over the ids of a conversation in turn, from those
already `seen`. -/
def positions {α : Type} [DecidableEq α] (seen : List α) : List α → List Nat
  | [] => []
  | x :: xs =>
    seen.idxOf x :: positions (if x ∈ seen then seen else seen ++ [x]) xs

/-! ## Sizes -/

/-- A length a `u64` holds. -/
def Fits (n : Nat) : Prop := n < 256 ^ 8

/-- Every length in the block is one a `u64` holds. -/
def Block.Fits : Block → Prop
  | .text t => Canon.Fits t.length
  | .use c n i => Canon.Fits c.length ∧ Canon.Fits n.length ∧ Canon.Fits i.length
  | .result c _ t ms => Canon.Fits c.length ∧ Canon.Fits t.length ∧ Canon.Fits ms.length ∧
      ∀ p ∈ ms, Canon.Fits p.1.length ∧ Canon.Fits p.2.length
  | .part k v => Canon.Fits k.length ∧ Canon.Fits v.length

/-- Every length in the message is one a `u64` holds. -/
def Message.Fits (m : Message) : Prop :=
  Canon.Fits m.blocks.length ∧ ∀ b ∈ m.blocks, b.Fits

/-- Every length in the parts is one a `u64` holds. -/
def PartsFit (ps : List Bytes) : Prop := Fits ps.length ∧ ∀ p ∈ ps, Fits p.length

/-! ## Reading the bytes back -/

theorem le_length (w n : Nat) : (le w n).length = w := by
  induction w generalizing n with
  | zero => rfl
  | succ w ih => simp [le, ih]

theorem le_inj {w n m : Nat} (hn : n < 256 ^ w) (hm : m < 256 ^ w) (h : le w n = le w m) :
    n = m := by
  induction w generalizing n m with
  | zero => simp at hn hm; omega
  | succ w ih =>
    simp only [le, List.cons.injEq] at h
    have := ih (div_lt_pow hn) (div_lt_pow hm) h.2
    omega

theorem count_append {n m : Nat} (hn : Fits n) (hm : Fits m) {r s : Bytes}
    (h : count n ++ r = count m ++ s) : n = m ∧ r = s := by
  have := List.append_inj h (by simp [count, le_length])
  exact ⟨le_inj hn hm this.1, this.2⟩

/-- A field ends where its length says, whatever follows it. -/
theorem field_append {a b : Bytes} (ha : Fits a.length) (hb : Fits b.length) {r s : Bytes}
    (h : field a ++ r = field b ++ s) : a = b ∧ r = s := by
  simp only [field, List.append_assoc] at h
  have := count_append ha hb h
  exact List.append_inj this.2 this.1

theorem bit_inj {a b : Bool} (h : a.toNat = b.toNat) : a = b := by
  cases a <;> cases b <;> simp at h <;> rfl

theorem pairs_append {ps qs : List (Bytes × Bytes)} (hl : ps.length = qs.length)
    (hp : ∀ p ∈ ps, Fits p.1.length ∧ Fits p.2.length)
    (hq : ∀ p ∈ qs, Fits p.1.length ∧ Fits p.2.length) {r s : Bytes}
    (h : ps.flatMap encPair ++ r = qs.flatMap encPair ++ s) : ps = qs ∧ r = s := by
  induction ps generalizing qs with
  | nil => cases qs with
    | nil => exact ⟨rfl, by simpa using h⟩
    | cons => simp at hl
  | cons p ps ih => cases qs with
    | nil => simp at hl
    | cons q qs =>
      simp only [List.flatMap_cons, encPair, List.append_assoc] at h
      have ⟨h1, h⟩ := field_append (hp p (by simp)).1 (hq q (by simp)).1 h
      have ⟨h2, h⟩ := field_append (hp p (by simp)).2 (hq q (by simp)).2 h
      have ⟨h3, h⟩ := ih (by simpa using hl) (fun x hx => hp x (by simp [hx]))
        (fun x hx => hq x (by simp [hx])) h
      exact ⟨by rw [Prod.ext h1 h2, h3], h⟩

/-- What follows a block never starts with the media mark, so a result without
media is not read as one with. -/
def NoMark (r : Bytes) : Prop := r.head? ≠ some 77

theorem noMark_blocks (bs : List Block) : NoMark (bs.flatMap encBlock) := by
  cases bs with
  | nil => simp [NoMark]
  | cons b bs => cases b <;> simp [NoMark, encBlock]

theorem media_append {ps qs : List (Bytes × Bytes)} (hpl : Fits ps.length) (hql : Fits qs.length)
    (hp : ∀ p ∈ ps, Fits p.1.length ∧ Fits p.2.length)
    (hq : ∀ p ∈ qs, Fits p.1.length ∧ Fits p.2.length) {r s : Bytes} (hr : NoMark r)
    (hs : NoMark s) (h : encMedia ps ++ r = encMedia qs ++ s) : ps = qs ∧ r = s := by
  cases ps with
  | nil => cases qs with
    | nil => exact ⟨rfl, by simpa [encMedia] using h⟩
    | cons => simp [encMedia] at h; simp [NoMark, h] at hr
  | cons p ps => cases qs with
    | nil => simp [encMedia] at h; simp [NoMark, ← h] at hs
    | cons q qs =>
      simp only [encMedia, List.cons_append, List.cons.injEq, true_and, List.append_assoc] at h
      have ⟨hl, h⟩ := count_append hpl hql h
      exact pairs_append hl hp hq h

theorem block_append {a b : Block} (ha : a.Fits) (hb : b.Fits) {r s : Bytes} (hr : NoMark r)
    (hs : NoMark s) (h : encBlock a ++ r = encBlock b ++ s) : a = b ∧ r = s := by
  cases a <;> cases b <;>
    simp only [encBlock, List.cons_append, List.cons.injEq, List.append_assoc,
      Nat.reduceEqDiff, false_and, true_and] at h
  case text.text =>
    have ⟨h1, h⟩ := field_append ha hb h
    exact ⟨by rw [h1], h⟩
  case use.use =>
    have ⟨h1, h⟩ := field_append ha.1 hb.1 h
    have ⟨h2, h⟩ := field_append ha.2.1 hb.2.1 h
    have ⟨h3, h⟩ := field_append ha.2.2 hb.2.2 h
    exact ⟨by rw [h1, h2, h3], h⟩
  case result.result =>
    have ⟨h1, h⟩ := field_append ha.1 hb.1 h
    simp only [List.cons.injEq] at h
    have ⟨h3, h4⟩ := field_append ha.2.1 hb.2.1 h.2
    have ⟨h5, h6⟩ := media_append ha.2.2.1 hb.2.2.1 ha.2.2.2 hb.2.2.2 hr hs h4
    refine ⟨?_, h6⟩
    rw [h1, h3, h5, bit_inj h.1]
  case part.part =>
    have ⟨h1, h⟩ := field_append ha.1 hb.1 h
    have ⟨h2, h⟩ := field_append ha.2 hb.2 h
    exact ⟨by rw [h1, h2], h⟩

theorem blocks_inj {as bs : List Block} (hl : as.length = bs.length) (ha : ∀ b ∈ as, b.Fits)
    (hb : ∀ b ∈ bs, b.Fits) (h : as.flatMap encBlock = bs.flatMap encBlock) : as = bs := by
  induction as generalizing bs with
  | nil => cases bs with
    | nil => rfl
    | cons => simp at hl
  | cons a as ih => cases bs with
    | nil => simp at hl
    | cons b bs =>
      simp only [List.flatMap_cons] at h
      have ⟨h1, h⟩ := block_append (ha a (by simp)) (hb b (by simp)) (noMark_blocks as)
        (noMark_blocks bs) h
      rw [h1, ih (by simpa using hl) (fun x hx => ha x (by simp [hx]))
        (fun x hx => hb x (by simp [hx])) h]

theorem parts_inj {ps qs : List Bytes} (hp : PartsFit ps) (hq : PartsFit qs)
    (h : ofInput ps = ofInput qs) : ps = qs := by
  have ⟨hl, hf⟩ := count_append hp.1 hq.1 h
  clear h
  replace hp := hp.2
  replace hq := hq.2
  induction ps generalizing qs with
  | nil => cases qs with
    | nil => rfl
    | cons => simp at hl
  | cons p ps ih => cases qs with
    | nil => simp at hl
    | cons q qs =>
      simp only [List.flatMap_cons] at hf
      have ⟨h1, h⟩ := field_append (hp p (by simp)) (hq q (by simp)) hf
      rw [h1, ih (by simpa using hl) h (fun x hx => hp x (by simp [hx]))
        (fun x hx => hq x (by simp [hx]))]

theorem role_fits (r : Role) : Fits r.name.length := by cases r <;> simp [Role.name, Fits]

theorem role_inj {r s : Role} (h : r.name = s.name) : r = s := by
  cases r <;> cases s <;> simp [Role.name] at h <;> rfl

/-- The bytes a message's key hashes are those of no other message, and under no
other parent. -/
theorem message_exact {p q : Bytes} {m n : Message} (hp : Fits p.length) (hq : Fits q.length)
    (hm : m.Fits) (hn : n.Fits) : childInput p m = childInput q n ↔ p = q ∧ m = n := by
  constructor
  · intro h
    have ⟨h1, h⟩ := field_append hp hq h
    have ⟨h2, h⟩ := field_append (role_fits _) (role_fits _) h
    have ⟨h3, h⟩ := count_append hm.1 hn.1 h
    refine ⟨h1, ?_⟩
    cases m; cases n
    simp only [Message.mk.injEq]
    exact ⟨role_inj h2, blocks_inj h3 hm.2 hn.2 h⟩
  · rintro ⟨rfl, rfl⟩
    rfl

/-- Two keys of nodes that are not messages are one only for one kind and the
same parts, or where the hash gave two inputs one digest. -/
theorem parts_exact (H : Hash) {k l : Bytes} {ps qs : List Bytes} (hp : PartsFit ps)
    (hq : PartsFit qs) (h : ofKey H k ps = ofKey H l qs) :
    (k = l ∧ ps = qs) ∨
      (ofInput ps ≠ ofInput qs ∧ H.digest (ofInput ps) = H.digest (ofInput qs)) := by
  have ⟨h1, h2⟩ := List.append_inj' h (by simp [H.length])
  simp only [List.cons.injEq, true_and] at h2
  by_cases he : ofInput ps = ofInput qs
  · exact Or.inl ⟨h1, parts_inj hp hq he⟩
  · exact Or.inr ⟨he, h2⟩

theorem convKey_fits (H : Hash) (env : List Bytes) (ms : List Message) :
    Fits (convKey H env ms).length := by
  cases ms <;> simp [convKey, ofKey, childKey, envKind, H.length, Fits]

/-- Two conversations have one key only when they began in the same environment
and hold the same messages, or where the hash gave two of the inputs they
hashed one digest. -/
theorem conversation_exact (H : Hash) {e f : List Bytes} {ms ns : List Message}
    (he : PartsFit e) (hf : PartsFit f) (hm : ∀ m ∈ ms, m.Fits) (hn : ∀ n ∈ ns, n.Fits)
    (h : convKey H e ms = convKey H f ns) :
    (e = f ∧ ms = ns) ∨
      ∃ x ∈ hashed H e ms, ∃ y ∈ hashed H f ns, x ≠ y ∧ H.digest x = H.digest y := by
  induction ms generalizing ns with
  | nil => cases ns with
    | nil =>
      rcases parts_exact H he hf h with h | h
      · exact Or.inl ⟨h.2, rfl⟩
      · exact Or.inr ⟨_, by simp [hashed], _, by simp [hashed], h⟩
    | cons => simp [convKey, ofKey, childKey, envKind] at h
  | cons m ms ih => cases ns with
    | nil => simp [convKey, ofKey, childKey, envKind] at h
    | cons n ns =>
      simp only [convKey, childKey, List.append_cancel_left_eq] at h
      by_cases hi : childInput (convKey H e ms) m = childInput (convKey H f ns) n
      · have ⟨hk, hmn⟩ := (message_exact (convKey_fits H e ms) (convKey_fits H f ns)
          (hm m (by simp)) (hn n (by simp))).mp hi
        rcases ih (fun x hx => hm x (by simp [hx])) (fun x hx => hn x (by simp [hx])) hk with
          ⟨h1, h2⟩ | ⟨x, hx, y, hy, hxy⟩
        · exact Or.inl ⟨h1, by rw [hmn, h2]⟩
        · exact Or.inr ⟨x, by simp [hashed, hx], y, by simp [hashed, hy], hxy⟩
      · exact Or.inr ⟨_, by simp [hashed], _, by simp [hashed], hi, h⟩

/-! ## Call ids -/

/-- The ids handed a position once `xs` are read. -/
def seenAfter {α : Type} [DecidableEq α] (seen : List α) : List α → List α
  | [] => seen
  | x :: xs => seenAfter (if x ∈ seen then seen else seen ++ [x]) xs

theorem seen_grows {α : Type} [DecidableEq α] (seen xs : List α) :
    ∃ more, seenAfter seen xs = seen ++ more := by
  induction xs generalizing seen with
  | nil => exact ⟨[], by simp [seenAfter]⟩
  | cons x xs ih =>
    have ⟨more, h⟩ := ih (if x ∈ seen then seen else seen ++ [x])
    by_cases hx : x ∈ seen
    · exact ⟨more, by simpa [seenAfter, hx] using h⟩
    · exact ⟨x :: more, by simpa [seenAfter, hx] using h⟩

theorem all_seen {α : Type} [DecidableEq α] (seen xs : List α) :
    ∀ x ∈ xs, x ∈ seenAfter seen xs := by
  induction xs generalizing seen with
  | nil => simp
  | cons y xs ih =>
    intro x hx
    rcases List.mem_cons.mp hx with rfl | hx
    · have ⟨more, h⟩ := seen_grows (if x ∈ seen then seen else seen ++ [x]) xs
      rw [seenAfter, h]
      by_cases hs : x ∈ seen <;> simp [hs]
    · exact ih _ x hx

/-- An id's position is where it stands among all the ids handed one. -/
theorem positions_eq {α : Type} [DecidableEq α] (seen xs : List α) :
    positions seen xs = xs.map (seenAfter seen xs).idxOf := by
  induction xs generalizing seen with
  | nil => rfl
  | cons x xs ih =>
    simp only [positions, List.map_cons, List.cons.injEq, seenAfter]
    refine ⟨?_, ih _⟩
    have ⟨more, h⟩ := seen_grows (if x ∈ seen then seen else seen ++ [x]) xs
    rw [h]
    by_cases hs : x ∈ seen
    · simp [hs, List.idxOf_append]
    · simp [hs, List.idxOf_append, List.idxOf_eq_length hs]

theorem idxOf_inj {α : Type} [DecidableEq α] {l : List α} {a b : α} (ha : a ∈ l)
    (h : l.idxOf a = l.idxOf b) : a = b := by
  have hl := List.idxOf_lt_length_of_mem ha
  have h1 := List.getElem_idxOf hl
  have h2 := List.getElem_idxOf (h ▸ hl)
  rw [← h1, ← h2]
  simp [h]

theorem idxOf_pairs {α β : Type} [DecidableEq α] [DecidableEq β] {z : List (α × β)} {p : α × β}
    (h : ∀ q ∈ z, q.1 = p.1 ↔ q.2 = p.2) :
    (z.map Prod.fst).idxOf p.1 = (z.map Prod.snd).idxOf p.2 ∧
      (p.1 ∈ z.map Prod.fst ↔ p.2 ∈ z.map Prod.snd) := by
  induction z with
  | nil => simp
  | cons q z ih =>
    have ⟨h1, h2⟩ := ih (fun x hx => h x (by simp [hx]))
    have hq := h q (by simp)
    simp only [List.map_cons, List.idxOf_cons, List.mem_cons, h2, eq_comm (a := p.1),
      eq_comm (a := p.2), hq]
    refine ⟨?_, trivial⟩
    by_cases hp : q.2 = p.2
    · simp [hp, hq.mpr hp]
    · have : ¬ q.1 = p.1 := fun h => hp (hq.mp h)
      simp [hp, this, h1]

theorem positions_pairs {α β : Type} [DecidableEq α] [DecidableEq β] (z w : List (α × β))
    (h : ∀ p ∈ z ++ w, ∀ q ∈ z ++ w, p.1 = q.1 ↔ p.2 = q.2) :
    positions (z.map Prod.fst) (w.map Prod.fst) = positions (z.map Prod.snd) (w.map Prod.snd) := by
  induction w generalizing z with
  | nil => rfl
  | cons p w ih =>
    have ⟨h1, h2⟩ := idxOf_pairs (z := z) (p := p)
      (fun q hq => h q (by simp [hq]) p (by simp))
    simp only [List.map_cons, positions, h1, List.cons.injEq, true_and]
    by_cases hp : p.2 ∈ z.map Prod.snd
    · rw [ite_eq_left (h2.mpr hp), ite_eq_left hp]
      exact ih z (fun a ha b hb => h a (by simp at ha ⊢; grind) b (by simp at hb ⊢; grind))
    · rw [ite_eq_right (fun x => hp (h2.mp x)), ite_eq_right hp]
      have := ih (z ++ [p]) (fun a ha b hb => h a (by simpa using ha) b (by simpa using hb))
      simpa using this

/-- Two conversations' ids are numbered alike exactly when the same places share
an id in both: which ids a run happened to use is lost, and which result answers
which call is not. -/
theorem positions_iff {α β : Type} [DecidableEq α] [DecidableEq β] (w : List (α × β)) :
    positions [] (w.map Prod.fst) = positions [] (w.map Prod.snd) ↔
      ∀ p ∈ w, ∀ q ∈ w, p.1 = q.1 ↔ p.2 = q.2 := by
  constructor
  · intro h
    rw [positions_eq, positions_eq, List.map_map, List.map_map, List.map_inj_left] at h
    intro p hp q hq
    have ep := h p hp
    have eq := h q hq
    simp only [Function.comp] at ep eq
    constructor
    · intro e
      rw [e, eq] at ep
      exact (idxOf_inj (all_seen _ _ _ (List.mem_map_of_mem hq)) ep).symm
    · intro e
      rw [e, ← eq] at ep
      exact idxOf_inj (all_seen _ _ _ (List.mem_map_of_mem hp)) ep
  · intro h
    exact positions_pairs [] w (by simpa using h)

/-! ## Why the lengths -/

/-- Text blocks written as a tag and the text alone. -/
def tagged (texts : List Bytes) : Bytes := texts.flatMap (84 :: ·)

/-- Without lengths, the texts `a` and `b` are written as the one text `aTb`. -/
theorem tags_alone_collide : tagged [[97], [98]] = tagged [[97, 84, 98]] := by decide

end Drsg.Canon
