/-!
The snapshot stream of `crates/dr-strange-core/src/api/snapshot.rs`.

A bundle is a run of frames, each behind its body's length in four
little-endian bytes, read until the stream ends between two frames. A frame's
body is a postcard `Frame`; the model needs only two facts about it: a body that
starts with byte 0 is a `Manifest`, whose next byte is its format, and the body
`[9]` is `End`. `Database::restore` accepts what it read when there is a
manifest of a format it knows and, from format 3 on, the stream closed with
`End` and nothing after it.
-/

namespace Drsg.Frames

/-- `v` as `w` little-endian bytes. -/
def le : Nat → Nat → List Nat
  | 0, _ => []
  | w + 1, v => v % 256 :: le w (v / 256)

/-- The number a little-endian byte string spells. -/
def unle : List Nat → Nat
  | [] => 0
  | b :: bs => b + 256 * unle bs

theorem le_length (w v : Nat) : (le w v).length = w := by
  induction w generalizing v <;> simp [le, *]

theorem unle_le (w v : Nat) (h : v < 256 ^ w) : unle (le w v) = v := by
  induction w generalizing v with
  | zero => simp [le, unle] at *; omega
  | succ w ih =>
    simp only [le, unle]
    rw [ih (v / 256) (by rw [Nat.pow_succ, Nat.mul_comm] at h; exact Nat.div_lt_of_lt_mul h)]
    omega

/-- One frame on the wire: its body's length, then the body (`write_frame`). -/
def frame (body : List Nat) : List Nat := le 4 body.length ++ body

/-- A bundle: its frames, one after another. -/
def stream : List (List Nat) → List Nat
  | [] => []
  | b :: bs => frame b ++ stream bs

/-- Every frame up to where the stream ends, or `none` when it ends inside a
frame's length or body: `read_frame` called until it reports the end. -/
def readAll : List Nat → Option (List (List Nat))
  | [] => some []
  | b :: t =>
    if (b :: t).length < 4 then none
    else if ((b :: t).drop 4).length < unle ((b :: t).take 4) then none
    else (readAll (((b :: t).drop 4).drop (unle ((b :: t).take 4)))).map
      (((b :: t).drop 4).take (unle ((b :: t).take 4)) :: ·)
termination_by bs => bs.length
decreasing_by simp only [List.length_drop, List.length_cons]; omega

/-- The body of `Frame::End`, the enum's tenth variant. -/
def endBody : List Nat := [9]

/-- Whether a body is a `Frame::Manifest`, the enum's first variant. -/
def isManifest (b : List Nat) : Bool := b.head? == some 0

/-- A manifest's format: the byte after its variant (one varint byte below 128). -/
def formatOf (b : List Nat) : Nat := b.getD 1 0

/-- The first format whose bundles close with `End` (`END_MARKED_FORMAT`). -/
def endMarked : Nat := 3

/-- What `Database::restore` makes of the frames it read: whether it commits
them. `fmt` is the last manifest's format, `ended` whether `End` was read. -/
def accept : List (List Nat) → Option Nat → Bool → Bool
  | [], none, _ => false
  | [], some f, ended => !(decide (endMarked ≤ f) && !ended)
  | b :: bs, fmt, ended =>
    if ended then false
    else if isManifest b then
      if 1 ≤ formatOf b ∧ formatOf b ≤ endMarked then accept bs (some (formatOf b)) ended
      else false
    else accept bs fmt (ended || b == endBody)

/-- Whether a restore of these bytes succeeds. -/
def restore (bs : List Nat) : Bool :=
  match readAll bs with
  | none => false
  | some fs => accept fs none false

/-- A frame that fits the four-byte length `write_frame` gives it. -/
def Fits (fs : List (List Nat)) : Prop := ∀ b ∈ fs, b.length < 256 ^ 4

theorem readAll_nonempty (bs : List Nat) (h : bs ≠ []) :
    readAll bs =
      if bs.length < 4 then none
      else if (bs.drop 4).length < unle (bs.take 4) then none
      else (readAll ((bs.drop 4).drop (unle (bs.take 4)))).map
        ((bs.drop 4).take (unle (bs.take 4)) :: ·) := by
  cases bs with
  | nil => contradiction
  | cons b t => rw [readAll]

/-- Reading a frame, then the rest. -/
theorem readAll_frame (b rest : List Nat) (hb : b.length < 256 ^ 4) :
    readAll (frame b ++ rest) = (readAll rest).map (b :: ·) := by
  have hl : (le 4 b.length).length = 4 := le_length 4 b.length
  have hne : frame b ++ rest ≠ [] := by
    intro h; have := congrArg List.length h; simp [frame, hl] at this
  rw [readAll_nonempty _ hne]
  have htake : (frame b ++ rest).take 4 = le 4 b.length := by
    simp [frame, hl]
  have hdrop : (frame b ++ rest).drop 4 = b ++ rest := by
    simp [frame, hl]
  rw [htake, hdrop, unle_le 4 b.length hb]
  have h1 : ¬ (frame b ++ rest).length < 4 := by simp [frame, hl]
  have h2 : ¬ (b ++ rest).length < b.length := by simp
  simp only [h1, h2, ite_false, List.drop_left, List.take_left]

/-- A whole bundle reads back as the frames written. -/
theorem readAll_stream (fs : List (List Nat)) (h : Fits fs) : readAll (stream fs) = some fs := by
  induction fs with
  | nil => simp [stream, readAll]
  | cons b bs ih =>
    simp only [stream]
    rw [readAll_frame b _ (h b (by simp)), ih (fun x hx => h x (by simp [hx]))]
    rfl

/-- A bundle cut anywhere short of its end reads, if at all, as a proper prefix
of its frames. -/
theorem readAll_cut (fs : List (List Nat)) (h : Fits fs) (k : Nat)
    (hk : k < (stream fs).length) :
    readAll ((stream fs).take k) = none ∨
      ∃ gs, readAll ((stream fs).take k) = some gs ∧ gs.length < fs.length ∧
        gs = fs.take gs.length := by
  induction fs generalizing k with
  | nil => simp [stream] at hk
  | cons b bs ih =>
    have hb : b.length < 256 ^ 4 := h b (by simp)
    have hl : (le 4 b.length).length = 4 := le_length 4 b.length
    have hfl : (frame b).length = 4 + b.length := by simp [frame, hl]
    simp only [stream] at hk ⊢
    by_cases hle : k ≤ (frame b).length
    · rw [List.take_append_of_le_length hle]
      by_cases h0 : k = 0
      · subst h0; right; exact ⟨[], by simp [readAll], by simp, by simp⟩
      have hne : (frame b).take k ≠ [] := by
        simp [List.take_eq_nil_iff, h0, frame, le]
      by_cases h4 : k < 4
      · left; rw [readAll_nonempty _ hne]; simp [List.length_take]; omega
      by_cases hfull : k = (frame b).length
      · right
        have hbs : bs ≠ [] := by
          intro hn; subst hn; simp [stream] at hk; omega
        refine ⟨[b], ?_, ?_, ?_⟩
        · rw [hfull, List.take_length, ← List.append_nil (frame b), readAll_frame b [] hb]
          simp [readAll]
        · cases bs with
          | nil => contradiction
          | cons => simp
        · simp
      · left
        rw [readAll_nonempty _ hne]
        have hk4 : (List.take k (frame b)).length = k := by
          simp [List.length_take]; omega
        have htake : ((frame b).take k).take 4 = le 4 b.length := by
          rw [List.take_take, Nat.min_eq_left (by omega)]
          simp [frame, hl]
        rw [htake, unle_le 4 b.length hb]
        simp [List.length_drop, hk4]
        omega
    · have hgt : (frame b).length < k := by omega
      rw [List.take_append, List.take_of_length_le (by omega),
        readAll_frame b _ hb]
      have hk' : k - (frame b).length < (stream bs).length := by
        simp only [List.length_append] at hk; omega
      rcases ih (fun x hx => h x (by simp [hx])) _ hk' with hn | ⟨gs, hg, hlen, heq⟩
      · left; rw [hn]; rfl
      · right
        refine ⟨b :: gs, by rw [hg]; rfl, by simp; omega, ?_⟩
        simp only [List.length_cons, List.take_succ_cons]
        exact congrArg (b :: ·) heq

/-- A restore never commits frames that hold no `End` while every manifest
among them asks for one. -/
theorem accept_without_end (xs : List (List Nat)) (hend : endBody ∉ xs)
    (hfmt : ∀ b ∈ xs, isManifest b = true → endMarked ≤ formatOf b)
    (fmt : Option Nat) (hf : ∀ f, fmt = some f → endMarked ≤ f) :
    accept xs fmt false = false := by
  induction xs generalizing fmt with
  | nil =>
    cases fmt with
    | none => rfl
    | some f => simp [accept, hf f rfl]
  | cons b bs ih =>
    have hb : b ≠ endBody := fun e => hend (by simp [e])
    have hend' : endBody ∉ bs := fun m => hend (by simp [m])
    have hfmt' : ∀ x ∈ bs, isManifest x = true → endMarked ≤ formatOf x :=
      fun x hx => hfmt x (by simp [hx])
    simp only [accept, Bool.false_eq_true, ↓reduceIte]
    split
    · split
      · exact ih hend' hfmt' _ (fun f e => by
          cases e; exact hfmt b (by simp) (by assumption))
      · rfl
    · have hbe : (b == endBody) = false := by simp [hb]
      simp only [hbe, Bool.or_false]
      exact ih hend' hfmt' fmt hf

/-- **B14.** A format-3 bundle cut short anywhere — between two frames,
inside a length, inside a body — is refused. -/
theorem restore_refuses_a_cut (body : List (List Nat)) (h : Fits (body ++ [endBody]))
    (hend : endBody ∉ body)
    (hfmt : ∀ b ∈ body, isManifest b = true → endMarked ≤ formatOf b)
    (k : Nat) (hk : k < (stream (body ++ [endBody])).length) :
    restore ((stream (body ++ [endBody])).take k) = false := by
  unfold restore
  rcases readAll_cut _ h k hk with hn | ⟨gs, hg, hlen, heq⟩
  · rw [hn]
  · rw [hg]
    have hj : gs.length ≤ body.length := by simp at hlen; omega
    rw [heq, List.take_append_of_le_length hj]
    exact accept_without_end _ (fun m => hend (List.mem_of_mem_take m))
      (fun x hx => hfmt x (List.mem_of_mem_take hx)) none (by simp)

/-- A whole bundle — its manifest, frames that are neither a manifest nor
`End`, then `End` — restores. -/
theorem restore_accepts_the_whole (m : List Nat) (rest : List (List Nat))
    (h : Fits (m :: rest ++ [endBody])) (hm : isManifest m = true)
    (hf : 1 ≤ formatOf m ∧ formatOf m ≤ endMarked)
    (hrest : ∀ b ∈ rest, isManifest b = false ∧ b ≠ endBody) :
    restore (stream (m :: rest ++ [endBody])) = true := by
  unfold restore
  rw [readAll_stream _ h]
  simp only [List.cons_append, accept, Bool.false_eq_true, ↓reduceIte, hm, hf, and_self]
  suffices ∀ xs : List (List Nat), (∀ b ∈ xs, isManifest b = false ∧ b ≠ endBody) →
      accept (xs ++ [endBody]) (some (formatOf m)) false = true from this rest hrest
  intro xs hxs
  induction xs with
  | nil => simp [accept, isManifest, endBody]
  | cons b bs ih =>
    have ⟨hbm, hbe⟩ := hxs b (by simp)
    have hbq : (b == endBody) = false := by simp [hbe]
    simp only [List.cons_append, accept, Bool.false_eq_true, ↓reduceIte, hbm, hbq, Bool.or_false]
    exact ih (fun x hx => hxs x (by simp [hx]))

/-- A format-1 or format-2 bundle has no `End` and still restores whole. -/
theorem restore_accepts_a_legacy_bundle (m : List Nat) (rest : List (List Nat))
    (h : Fits (m :: rest)) (hm : isManifest m = true)
    (hf : 1 ≤ formatOf m ∧ formatOf m < endMarked)
    (hrest : ∀ b ∈ rest, isManifest b = false ∧ b ≠ endBody) :
    restore (stream (m :: rest)) = true := by
  unfold restore
  rw [readAll_stream _ h]
  have hle : formatOf m ≤ endMarked := Nat.le_of_lt hf.2
  simp only [accept, Bool.false_eq_true, ↓reduceIte, hm, hf.1, hle, and_self]
  suffices ∀ xs : List (List Nat), (∀ b ∈ xs, isManifest b = false ∧ b ≠ endBody) →
      accept xs (some (formatOf m)) false = true from this rest hrest
  intro xs hxs
  induction xs with
  | nil => simp [accept]; exact hf.2
  | cons b bs ih =>
    have ⟨hbm, hbe⟩ := hxs b (by simp)
    have hbq : (b == endBody) = false := by simp [hbe]
    simp only [accept, Bool.false_eq_true, ↓reduceIte, hbm, hbq, Bool.or_false]
    exact ih (fun x hx => hxs x (by simp [hx]))

/-- Why format 3 exists: without `End`, a bundle cut after its manifest
restores as an empty database. -/
theorem a_legacy_cut_restores (m : List Nat) (rest : List (List Nat))
    (h : Fits (m :: rest)) (hm : isManifest m = true)
    (hf : 1 ≤ formatOf m ∧ formatOf m < endMarked) :
    restore ((stream (m :: rest)).take (frame m).length) = true := by
  simp only [stream]
  rw [List.take_append_of_le_length (Nat.le_refl _), List.take_length,
    ← List.append_nil (frame m)]
  unfold restore
  rw [readAll_frame m [] (h m (by simp))]
  have hle : formatOf m ≤ endMarked := Nat.le_of_lt hf.2
  simp [readAll, accept, hm, hf.1, hle, hf.2]

end Drsg.Frames
