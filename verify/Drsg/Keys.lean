import Drsg.Bytes
import Drsg.Prefix

/-!
The key layouts of `storage/keys.rs`, and what the store relies on them for:

* every parser undoes its encoder, and accepts only what the encoder writes;
* byte order is field order, plane first, so every per-plane and per-node scan
  is one contiguous range;
* the scan of a prefix returns exactly the keys of that node, label or plane;
* the meta table's key families never collide;
* an index declaration whose label holds a NUL does not read back as written.
-/

namespace Drsg.Keys

open Drsg

/-- Fits a `u32`. -/
abbrev U32 (n : Nat) : Prop := n < 256 ^ 4
/-- Fits a `u64`. -/
abbrev U64 (n : Nat) : Prop := n < 256 ^ 8

/-! ## Meta-table names -/

/-- `magic` -/
def magic : List Nat := [109, 97, 103, 105, 99]
/-- `format_version` -/
def formatVersion : List Nat := [102, 111, 114, 109, 97, 116, 95, 118, 101, 114, 115, 105, 111, 110]
/-- `next_node_id` -/
def nextNodeId : List Nat := [110, 101, 120, 116, 95, 110, 111, 100, 101, 95, 105, 100]
/-- `next_edge_id` -/
def nextEdgeId : List Nat := [110, 101, 120, 116, 95, 101, 100, 103, 101, 95, 105, 100]
/-- `next_plane_id` -/
def nextPlaneId : List Nat := [110, 101, 120, 116, 95, 112, 108, 97, 110, 101, 95, 105, 100]
/-- `next_label_id` -/
def nextLabelId : List Nat := [110, 101, 120, 116, 95, 108, 97, 98, 101, 108, 95, 105, 100]
/-- `next_edge_type_id` -/
def nextEdgeTypeId : List Nat :=
  [110, 101, 120, 116, 95, 101, 100, 103, 101, 95, 116, 121, 112, 101, 95, 105, 100]
/-- `commit_seq` -/
def commitSeq : List Nat := [99, 111, 109, 109, 105, 116, 95, 115, 101, 113]
/-- `commit_time` -/
def commitTime : List Nat := [99, 111, 109, 109, 105, 116, 95, 116, 105, 109, 101]
/-- `counters/` -/
def countersTag : List Nat := [99, 111, 117, 110, 116, 101, 114, 115, 47]
/-- `expiry/` -/
def expiryTag : List Nat := [101, 120, 112, 105, 114, 121, 47]
/-- `hist:` -/
def histTag : List Nat := [104, 105, 115, 116, 58]
/-- `vidx:` -/
def vidxTag : List Nat := [118, 105, 100, 120, 58]
/-- `kidx:` -/
def kidxTag : List Nat := [107, 105, 100, 120, 58]
/-- `dl:` -/
def dlTag : List Nat := [100, 108, 58]
/-- `dlr:` -/
def dlrTag : List Nat := [100, 108, 114, 58]
/-- `dt:` -/
def dtTag : List Nat := [100, 116, 58]
/-- `dtr:` -/
def dtrTag : List Nat := [100, 116, 114, 58]

/-! ## Encoders -/

/-- `plane_key` -/
def planeKey (p : Nat) : List Nat := be 4 p
/-- `node_key` and `edge_key` -/
def nodeKey (p n : Nat) : List Nat := be 4 p ++ be 8 n
/-- `node_plane_key` -/
def nodePlaneKey (n : Nat) : List Nat := be 8 n
/-- `ext_key_key` -/
def extKey (p : Nat) (s : List Nat) : List Nat := be 4 p ++ s
/-- `label_idx_key` -/
def labelIdxKey (p l n : Nat) : List Nat := be 4 p ++ be 4 l ++ be 8 n
/-- `label_idx_prefix` -/
def labelIdxPrefix (p l : Nat) : List Nat := be 4 p ++ be 4 l
/-- `adj_key` -/
def adjKey (p f t d e : Nat) : List Nat := be 4 p ++ be 8 f ++ be 4 t ++ be 8 d ++ be 8 e
/-- `adj_prefix` -/
def adjPrefix (p f : Nat) : List Nat := be 4 p ++ be 8 f
/-- `adj_prefix_typed` -/
def adjPrefixTyped (p f t : Nat) : List Nat := be 4 p ++ be 8 f ++ be 4 t
/-- `counters_key` -/
def countersKey (p : Nat) : List Nat := countersTag ++ be 4 p
/-- `expiry_key` -/
def expiryKey (p : Nat) : List Nat := expiryTag ++ be 4 p
/-- `history_key` -/
def historyKey (i : Nat) : List Nat := histTag ++ be 8 i
/-- `vindex_decl_key` and `kindex_decl_key`, by their tag. -/
def declKey (tag : List Nat) (p : Nat) (label prop : List Nat) : List Nat :=
  tag ++ be 4 p ++ label ++ 0 :: prop
/-- `dict_label_key` and `dict_edge_type_key`, by their tag. -/
def dictKey (tag name : List Nat) : List Nat := tag ++ name
/-- `dict_label_rev_key` and `dict_edge_type_rev_key`, by their tag. -/
def dictRevKey (tag : List Nat) (id : Nat) : List Nat := tag ++ be 4 id

/-! ## Parsers -/

/-- `<[u8]>::strip_prefix` -/
def stripPrefix (tag k : List Nat) : Option (List Nat) :=
  if k.take tag.length = tag then some (k.drop tag.length) else none

/-- `parse_history_key` -/
def parseHistoryKey (k : List Nat) : Option Nat :=
  match stripPrefix histTag k with
  | some r => if r.length = 8 then some (unbe r) else none
  | none => none

/-- `parse_node_key` -/
def parseNodeKey (k : List Nat) : Option (Nat × Nat) :=
  if k.length = 12 then some (unbe (k.take 4), unbe (k.drop 4)) else none

/-- `label_idx_node` -/
def labelIdxNode (k : List Nat) : Option Nat :=
  if k.length = 16 then some (unbe ((k.drop 4).drop 4)) else none

/-- `AdjEntry` -/
structure Adj where
  plane : Nat
  src : Nat
  ty : Nat
  dst : Nat
  edge : Nat
deriving DecidableEq, Repr

/-- The fields of a 32-byte adjacency key, each read from where the previous
one ends: `key[4..12]` is `(k.drop 4).take 8`. -/
def adjFields (k : List Nat) : Adj :=
  let r1 := k.drop 4
  let r2 := r1.drop 8
  let r3 := r2.drop 4
  ⟨unbe (k.take 4), unbe (r1.take 8), unbe (r2.take 4), unbe (r3.take 8), unbe (r3.drop 8)⟩

/-- `parse_adj_key` -/
def parseAdjKey (k : List Nat) : Option Adj :=
  if k.length = 32 then some (adjFields k) else none

/-- `parse_index_decl_key`; `valid` stands for `String::from_utf8` succeeding,
so the theorems hold for any validator that accepts the names written. -/
def parseDecl (valid : List Nat → Bool) (tag k : List Nat) :
    Option (Nat × List Nat × List Nat) :=
  match stripPrefix tag k with
  | none => none
  | some rest =>
    if rest.length < 4 then none
    else
      let tail := rest.drop 4
      match tail.findIdx? (· == 0) with
      | none => none
      | some i =>
        let l := tail.take i
        let pr := tail.drop (i + 1)
        if valid l && valid pr then some (unbe (rest.take 4), l, pr) else none

/-! ## Slicing lemmas -/

@[simp] theorem take_be (w n : Nat) (r : List Nat) : (be w n ++ r).take w = be w n := by
  simp

@[simp] theorem drop_be (w n : Nat) (r : List Nat) : (be w n ++ r).drop w = r := by
  simp

theorem be_eq_iff {w n m : Nat} (hn : n < 256 ^ w) (hm : m < 256 ^ w) :
    be w n = be w m ↔ n = m :=
  ⟨be_inj hn hm, fun h => h ▸ rfl⟩

/-- A slice of a checked key, read back as a field and written again. -/
theorem be_unbe_slice {xs : List Nat} {w : Nat} (hok : Bytes.ok xs) (h : xs.length = w) :
    be w (unbe xs) = xs := by
  subst h; exact be_unbe hok

theorem ok_take {xs : List Nat} (h : Bytes.ok xs) (n : Nat) : Bytes.ok (xs.take n) :=
  fun b hb => h b (List.mem_of_mem_take hb)

theorem ok_drop {xs : List Nat} (h : Bytes.ok xs) (n : Nat) : Bytes.ok (xs.drop n) :=
  fun b hb => h b (List.mem_of_mem_drop hb)

/-! ## Round trips -/

theorem parseNodeKey_nodeKey {p n : Nat} (hp : U32 p) (hn : U64 n) :
    parseNodeKey (nodeKey p n) = some (p, n) := by
  simp [parseNodeKey, nodeKey, unbe_be hp, unbe_be hn]

theorem parseAdjKey_adjKey {p f t d e : Nat} (hp : U32 p) (hf : U64 f) (ht : U32 t)
    (hd : U64 d) (he : U64 e) : parseAdjKey (adjKey p f t d e) = some ⟨p, f, t, d, e⟩ := by
  simp [parseAdjKey, adjFields, adjKey, unbe_be hp, unbe_be hf, unbe_be ht, unbe_be hd,
    unbe_be he]

theorem labelIdxNode_labelIdxKey (p l : Nat) {n : Nat} (hn : U64 n) :
    labelIdxNode (labelIdxKey p l n) = some n := by
  simp [labelIdxNode, labelIdxKey, unbe_be hn]

theorem parseHistoryKey_historyKey {i : Nat} (hi : U64 i) :
    parseHistoryKey (historyKey i) = some i := by
  simp [parseHistoryKey, historyKey, stripPrefix, histTag, unbe_be hi]

/-! ## Parsers accept only what encoders write -/

theorem nodeKey_of_parse {k : List Nat} {p n : Nat} (hok : Bytes.ok k)
    (h : parseNodeKey k = some (p, n)) : nodeKey p n = k := by
  simp only [parseNodeKey] at h
  split at h
  · next hl =>
    simp only [Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    simp only [nodeKey]
    rw [be_unbe_slice (ok_take hok 4) (by simp [hl]),
      be_unbe_slice (ok_drop hok 4) (by simp [hl]), List.take_append_drop]
  · simp at h

theorem adjKey_of_parse {k : List Nat} {a : Adj} (hok : Bytes.ok k)
    (h : parseAdjKey k = some a) : adjKey a.plane a.src a.ty a.dst a.edge = k := by
  simp only [parseAdjKey] at h
  split at h
  · next hl =>
    simp only [Option.some.injEq] at h
    subst h
    have ok1 := ok_drop hok 4
    have ok2 := ok_drop ok1 8
    have ok3 := ok_drop ok2 4
    simp only [adjKey, adjFields, List.append_assoc]
    rw [be_unbe_slice (ok_take hok 4) (by simp [hl]),
      be_unbe_slice (ok_take ok1 8) (by simp [hl]),
      be_unbe_slice (ok_take ok2 4) (by simp [hl]),
      be_unbe_slice (ok_take ok3 8) (by simp [hl]),
      be_unbe_slice (ok_drop ok3 8) (by simp [hl])]
    simp only [List.take_append_drop]
  · simp at h

/-! ## Byte order is field order -/

theorem nodeKey_lt_iff {p n p' n' : Nat} (hp : U32 p) (hn : U64 n) (hp' : U32 p')
    (hn' : U64 n') :
    lexLt (nodeKey p n) (nodeKey p' n') ↔ p < p' ∨ (p = p' ∧ n < n') := by
  simp only [nodeKey]
  rw [lexLt_append (by simp), be_lt_iff hp hp', be_eq_iff hp hp', be_lt_iff hn hn']

theorem labelIdxKey_lt_iff {p l n p' l' n' : Nat} (hp : U32 p) (hl : U32 l) (hn : U64 n)
    (hp' : U32 p') (hl' : U32 l') (hn' : U64 n') :
    lexLt (labelIdxKey p l n) (labelIdxKey p' l' n') ↔
      p < p' ∨ (p = p' ∧ (l < l' ∨ (l = l' ∧ n < n'))) := by
  simp only [labelIdxKey, List.append_assoc]
  rw [lexLt_append (by simp), be_lt_iff hp hp', be_eq_iff hp hp',
    lexLt_append (by simp), be_lt_iff hl hl', be_eq_iff hl hl', be_lt_iff hn hn']

theorem adjKey_lt_iff {p f t d e p' f' t' d' e' : Nat}
    (hp : U32 p) (hf : U64 f) (ht : U32 t) (hd : U64 d) (he : U64 e)
    (hp' : U32 p') (hf' : U64 f') (ht' : U32 t') (hd' : U64 d') (he' : U64 e') :
    lexLt (adjKey p f t d e) (adjKey p' f' t' d' e') ↔
      p < p' ∨ (p = p' ∧ (f < f' ∨ (f = f' ∧ (t < t' ∨ (t = t' ∧
        (d < d' ∨ (d = d' ∧ e < e'))))))) := by
  simp only [adjKey, List.append_assoc]
  rw [lexLt_append (by simp), be_lt_iff hp hp', be_eq_iff hp hp',
    lexLt_append (by simp), be_lt_iff hf hf', be_eq_iff hf hf',
    lexLt_append (by simp), be_lt_iff ht ht', be_eq_iff ht ht',
    lexLt_append (by simp), be_lt_iff hd hd', be_eq_iff hd hd', be_lt_iff he he']

theorem historyKey_lt_iff {i j : Nat} (hi : U64 i) (hj : U64 j) :
    lexLt (historyKey i) (historyKey j) ↔ i < j := by
  simp only [historyKey]
  rw [lexLt_append rfl, be_lt_iff hi hj]
  simp [lexLt_irrefl]

/-- Plane is the leading dimension of every plane-keyed layout: whatever
follows, every key of a lower plane sorts first. -/
theorem plane_major {p p' : Nat} (hp : U32 p) (hp' : U32 p') (h : p < p')
    (s s' : List Nat) : lexLt (be 4 p ++ s) (be 4 p' ++ s') :=
  lexLt_append_of_lt (by simp) ((be_lt_iff hp hp').2 h) s s'

/-! ## A prefix scan returns exactly its node's, label's or plane's keys -/

/-- An adjacency key under `adj_prefix(p, f)` reads back plane `p` and node `f`. -/
theorem adj_prefix_sound {p f : Nat} (hp : U32 p) (hf : U64 f) {k : List Nat} {a : Adj}
    (hpre : adjPrefix p f <+: k) (h : parseAdjKey k = some a) : a.plane = p ∧ a.src = f := by
  obtain ⟨r, rfl⟩ := hpre
  simp only [parseAdjKey] at h
  split at h
  · simp only [Option.some.injEq] at h
    subst h
    simp [adjFields, adjPrefix, unbe_be hp, unbe_be hf]
  · simp at h

/-- The scan of `adj_prefix(p, f)` returns exactly the adjacency keys of `f` in `p`. -/
theorem adj_scan_exact {p f : Nat} (hp : U32 p) (hf : U64 f) {k : List Nat}
    (hok : Bytes.ok k) (hl : k.length = 32) :
    (lexLe (adjPrefix p f) k ∧ belowEnd (succ (adjPrefix p f)) k) ↔
      ∃ t d e, k = adjKey p f t d e := by
  rw [scan_range_iff_prefix _ hok]
  constructor
  · intro hpre
    have hparse : parseAdjKey k = some (adjFields k) := by simp [parseAdjKey, hl]
    obtain ⟨h1, h2⟩ := adj_prefix_sound hp hf hpre hparse
    have hk := adjKey_of_parse hok hparse
    rw [h1, h2] at hk
    exact ⟨_, _, _, hk.symm⟩
  · rintro ⟨t, d, e, rfl⟩
    exact ⟨be 4 t ++ be 8 d ++ be 8 e, by simp [adjPrefix, adjKey]⟩

/-- The scan of `adj_prefix_typed(p, f, t)` returns exactly the adjacency keys
of `f` in `p` through edge type `t`. -/
theorem adj_typed_scan_exact {p f t : Nat} {k : List Nat} (hok : Bytes.ok k) :
    (lexLe (adjPrefixTyped p f t) k ∧ belowEnd (succ (adjPrefixTyped p f t)) k) ↔
      ∃ r, k = adjPrefixTyped p f t ++ r := by
  rw [scan_range_iff_prefix _ hok]
  constructor
  · rintro ⟨r, rfl⟩; exact ⟨r, rfl⟩
  · rintro ⟨r, rfl⟩; exact ⟨r, rfl⟩

theorem adjPrefixTyped_prefix (p f t d e : Nat) : adjPrefixTyped p f t <+: adjKey p f t d e :=
  ⟨be 8 d ++ be 8 e, by simp [adjPrefixTyped, adjKey]⟩

/-- A typed adjacency key's type field is the scan's type: a typed scan never
returns another type's edge. -/
theorem adj_typed_prefix_sound {p f t : Nat} (hp : U32 p) (hf : U64 f) (ht : U32 t)
    {k : List Nat} {a : Adj} (hpre : adjPrefixTyped p f t <+: k)
    (h : parseAdjKey k = some a) : a.plane = p ∧ a.src = f ∧ a.ty = t := by
  obtain ⟨r, rfl⟩ := hpre
  simp only [parseAdjKey] at h
  split at h
  · simp only [Option.some.injEq] at h
    subst h
    simp [adjFields, adjPrefixTyped, unbe_be hp, unbe_be hf, unbe_be ht]
  · simp at h

theorem labelIdxPrefix_prefix (p l n : Nat) : labelIdxPrefix p l <+: labelIdxKey p l n :=
  ⟨be 8 n, rfl⟩

/-! ## The meta table's key families never collide -/

/-- Two byte strings differ at a position both reach. -/
def diverge : List Nat → List Nat → Bool
  | a :: as, b :: bs => a != b || diverge as bs
  | _, _ => false

theorem ne_of_diverge {a b : List Nat} (h : diverge a b = true) (x y : List Nat) :
    a ++ x ≠ b ++ y := by
  induction a generalizing b with
  | nil => simp [diverge] at h
  | cons c cs ih =>
    cases b with
    | nil => simp [diverge] at h
    | cons d ds =>
      simp only [diverge, Bool.or_eq_true, bne_iff_ne, ne_eq] at h
      intro e
      simp only [List.cons_append, List.cons.injEq] at e
      rcases h with h | h
      · exact h e.1
      · exact ih h e.2

/-- Every name and tag the meta table is keyed by: a fixed name is a whole
key, a tag is followed by its family's fields. -/
def metaTags : List (List Nat) :=
  [magic, formatVersion, nextNodeId, nextEdgeId, nextPlaneId, nextLabelId, nextEdgeTypeId,
    commitSeq, commitTime, countersTag, expiryTag, histTag, vidxTag, kidxTag,
    dlTag, dlrTag, dtTag, dtrTag]

/-- Every tag differs from every later one within both. -/
def allDiverge : List (List Nat) → Bool
  | [] => true
  | t :: ts => ts.all (fun u => diverge t u) && allDiverge ts

theorem pairwise_of_allDiverge {ts : List (List Nat)} (h : allDiverge ts = true) :
    ts.Pairwise (fun a b => ∀ x y, a ++ x ≠ b ++ y) := by
  induction ts with
  | nil => exact List.Pairwise.nil
  | cons t ts ih =>
    simp only [allDiverge, Bool.and_eq_true, List.all_eq_true] at h
    exact List.Pairwise.cons (fun u hu => ne_of_diverge (h.1 u hu)) (ih h.2)

theorem metaTags_allDiverge : allDiverge metaTags = true := by decide

/-- No key of one meta family equals a key of another, whatever their fields. -/
theorem meta_families_disjoint :
    metaTags.Pairwise (fun a b => ∀ x y, a ++ x ≠ b ++ y) :=
  pairwise_of_allDiverge metaTags_allDiverge

/-! ## Index declarations -/

theorem findIdx_nul {label prop : List Nat} (h : 0 ∉ label) :
    (label ++ 0 :: prop).findIdx? (· == 0) = some label.length := by
  induction label with
  | nil => simp [List.findIdx?_cons]
  | cons c cs ih =>
    have hc : c ≠ 0 := fun e => h (e ▸ List.mem_cons_self ..)
    have hcs : 0 ∉ cs := fun m => h (List.mem_cons_of_mem _ m)
    simp [List.findIdx?_cons, hc, ih hcs]

/-- A declaration whose names hold no NUL reads back as written. -/
theorem parseDecl_declKey (valid : List Nat → Bool) (tag : List Nat) {p : Nat}
    {label prop : List Nat} (hp : U32 p) (hnul : 0 ∉ label) (hl : valid label = true)
    (hpr : valid prop = true) :
    parseDecl valid tag (declKey tag p label prop) = some (p, label, prop) := by
  have hs : stripPrefix tag (declKey tag p label prop) = some (be 4 p ++ label ++ 0 :: prop) := by
    simp [stripPrefix, declKey, List.append_assoc]
  have hlen : ¬ (be 4 p ++ label ++ 0 :: prop).length < 4 := by simp
  simp only [parseDecl, hs, hlen, ite_false]
  simp only [List.append_assoc, drop_be, findIdx_nul hnul, take_be, unbe_be hp]
  simp [hl, hpr]

/-- The label a declaration reads back never holds a NUL. -/
theorem parseDecl_label_no_nul {valid : List Nat → Bool} {tag k : List Nat}
    {p : Nat} {l pr : List Nat} (h : parseDecl valid tag k = some (p, l, pr)) : 0 ∉ l := by
  simp only [parseDecl] at h
  split at h
  · simp at h
  · split at h
    · simp at h
    · split at h
      · simp at h
      · next i hi =>
        split at h
        · simp only [Option.some.injEq, Prod.mk.injEq] at h
          obtain ⟨-, rfl, -⟩ := h
          intro hm
          obtain ⟨j, hj, hjv⟩ := List.mem_iff_getElem.1 hm
          have hlt : j < i := by
            simp only [List.length_take] at hj; omega
          have := (List.findIdx?_eq_some_iff_getElem.1 hi).2.2 j hlt
          simp only [List.getElem_take] at hjv
          simp [hjv] at this
        · simp at h

/-- So a declaration whose label holds a NUL does not read back as written. -/
theorem parseDecl_nul_label_misreads (valid : List Nat → Bool) (tag : List Nat) (p : Nat)
    {label : List Nat} (prop : List Nat) (hnul : 0 ∈ label) :
    parseDecl valid tag (declKey tag p label prop) ≠ some (p, label, prop) :=
  fun h => parseDecl_label_no_nul h hnul

end Drsg.Keys
