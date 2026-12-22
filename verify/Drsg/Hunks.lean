/-!
The changed lines of a unified diff: `hunks` in
`crates/dr-strange-mcp/src/affected.rs`, which `affected` reads to find the
symbols a change touches.

A diff is files, each a preamble, a `+++` line naming the new side (or
`/dev/null` for a deleted file), and hunks: an `@@` header with both sides'
start and length, then that many lines of content. A content line is ` `, `-`
or `+` and any text, so it may read `+++ x` or `@@ …`; the code counts the
lines a header announces and reads each as content until both counts run out.

What the proof takes as given (`Sound`): that `side` reads back the numbers a
header is written with, and that `trim` leaves a path and `/dev/null` alone.
Both are text handling the differential test checks on real diffs.

The claim: on a well-formed diff `hunks` returns exactly each hunk's new-side
lines, under its own file, in order (`hunks_render`). Before the fix, reading
prefixes first, an added line `++ b/z` was taken for a file header, and the
next hunk was filed under `z` (`content_read_as_header`).
-/

namespace Drsg.Hunks

set_option linter.unusedSimpArgs false

/-- A line of the diff. -/
abbrev Line := List Char

/-- `+++ `. -/
def plusHdr : Line := ['+', '+', '+', ' ']
/-- `@@ `. -/
def atHdr : Line := ['@', '@', ' ']
/-- `b/`. -/
def bSlash : Line := ['b', '/']
/-- `/dev/null`. -/
def devNull : Line := ['/', 'd', 'e', 'v', '/', 'n', 'u', 'l', 'l']

/-- A line of a hunk's body. -/
inductive Body where
  | ctx (t : Line)
  | del (t : Line)
  | add (t : Line)
  | blank
  | noNl (t : Line)

/-- A hunk: the old side's start and length, the new side's, and its body. -/
structure Hunk where
  os : Nat
  ol : Nat
  ns : Nat
  nl : Nat
  body : List Body

/-- A file's section of the diff; `path` is `none` for a deleted file. -/
structure File where
  pre : List Line
  path : Option Line
  hunks : List Hunk

/-- A body line as the diff writes it. -/
def Body.render : Body → Line
  | .ctx t => ' ' :: t
  | .del t => '-' :: t
  | .add t => '+' :: t
  | .blank => []
  | .noNl t => '\\' :: t

/-- The old-side lines a body line is. -/
def Body.old : Body → Nat
  | .ctx _ | .del _ | .blank => 1
  | _ => 0

/-- The new-side lines a body line is. -/
def Body.new : Body → Nat
  | .ctx _ | .add _ | .blank => 1
  | _ => 0

/-- The text handling the proof does not look inside: how a header is
written, and `side` and `trim` as the code reads it. -/
structure Text where
  header : Hunk → Line
  side : Line → Char → Option (Nat × Nat)
  trim : Line → Line

/-- A path as git writes it: no whitespace. -/
def PathOk (p : Line) : Prop := ∀ c ∈ p, c ≠ ' ' ∧ c ≠ '\t'

/-- What the proof assumes of the text handling. -/
structure Sound (x : Text) : Prop where
  header_at : ∀ h, ∃ r, x.header h = atHdr ++ r
  side_old : ∀ h, x.side ((x.header h).drop 3) '-' = some (h.os, h.ol)
  side_new : ∀ h, x.side ((x.header h).drop 3) '+' = some (h.ns, h.nl)
  trim_path : ∀ p, PathOk p → x.trim (bSlash ++ p) = bSlash ++ p
  trim_null : x.trim devNull = devNull

/-- A file's lines. -/
def File.render (x : Text) (f : File) : List Line :=
  f.pre ++ [plusHdr ++ (match f.path with | some p => bSlash ++ p | none => devNull)] ++
    f.hunks.flatMap (fun h => x.header h :: h.body.map Body.render)

/-- A diff's lines. -/
def render (x : Text) (fs : List File) : List Line := fs.flatMap (File.render x)

/-- A hunk whose header counts its body. -/
def Hunk.Ok (h : Hunk) : Prop :=
  (h.body.map Body.old).sum = h.ol ∧ (h.body.map Body.new).sum = h.nl

/-- A file git could write: a preamble with no `+++ ` or `@@ ` line, a path,
and well-formed hunks. -/
def File.Ok (f : File) : Prop :=
  (∀ l ∈ f.pre, plusHdr.isPrefixOf l = false ∧ atHdr.isPrefixOf l = false) ∧
  (∀ p, f.path = some p → PathOk p) ∧ ∀ h ∈ f.hunks, h.Ok

/-- What a file's hunks should come back as: each new side's first and last
line, a deletion's at the line it was taken from. -/
def ranges (fs : List File) : List (Line × Nat × Nat) :=
  fs.flatMap fun f => match f.path with
    | none => []
    | some p => f.hunks.map fun h => (p, max h.ns 1, max h.ns 1 + (h.nl - 1))

/-! ## The code -/

/-- The reader's state: the file, the lines left of each side, the ranges so far. -/
structure St where
  path : Option Line
  o : Nat
  n : Nat
  out : List (Line × Nat × Nat)

/-- A line outside a hunk: a `+++ ` names the file, an `@@ ` opens a hunk. -/
def outside (x : Text) (st : St) (line : Line) : St :=
  if plusHdr.isPrefixOf line then
    let r := x.trim (line.drop 4)
    { st with path := if r = devNull then none else some (if bSlash.isPrefixOf r then r.drop 2 else r) }
  else if atHdr.isPrefixOf line then
    let rest := line.drop 3
    let o := ((x.side rest '-').map (·.2)).getD 0
    let n := ((x.side rest '+').map (·.2)).getD 0
    match st.path, x.side rest '+' with
    | some f, some (s, l) => { st with o := o, n := n, out := st.out ++ [(f, max s 1, max s 1 + (l - 1))] }
    | _, _ => { st with o := o, n := n }
  else st

/-- One line: content while a hunk has lines left, else `outside`. -/
def step (x : Text) (st : St) (line : Line) : St :=
  if st.o + st.n > 0 then
    match line with
    | [] => { st with o := st.o - 1, n := st.n - 1 }
    | ' ' :: _ => { st with o := st.o - 1, n := st.n - 1 }
    | '-' :: _ => { st with o := st.o - 1 }
    | '+' :: _ => { st with n := st.n - 1 }
    | '\\' :: _ => st
    | _ => outside x { st with o := 0, n := 0 } line
  else outside x st line

/-- `hunks`, as the ranges in the order it records them. -/
def hunks (x : Text) (lines : List Line) : List (Line × Nat × Nat) :=
  (lines.foldl (step x) ⟨none, 0, 0, []⟩).out

/-! ## Proofs -/

/-- A body runs its counts down to nothing and touches nothing else. -/
theorem body_run (x : Text) (body : List Body) : ∀ st : St,
    (body.map Body.old).sum = st.o → (body.map Body.new).sum = st.n →
    (body.map Body.render).foldl (step x) st = { st with o := 0, n := 0 } := by
  induction body with
  | nil =>
    intro st ho hn
    obtain ⟨p, o, n, out⟩ := st
    simp at ho hn; subst ho; subst hn; rfl
  | cons b bs ih =>
    intro st ho hn
    obtain ⟨p, o, n, out⟩ := st
    cases b with
    | ctx t =>
      simp [Body.old, Body.new] at ho hn
      simp only [List.map_cons, List.foldl_cons, Body.render]
      rw [show step x ⟨p, o, n, out⟩ (' ' :: t) = ⟨p, o - 1, n - 1, out⟩ by simp [step]; omega]
      rw [ih _ (by simp; omega) (by simp; omega)]
    | del t =>
      simp [Body.old, Body.new] at ho hn
      simp only [List.map_cons, List.foldl_cons, Body.render]
      rw [show step x ⟨p, o, n, out⟩ ('-' :: t) = ⟨p, o - 1, n, out⟩ by simp [step]; omega]
      rw [ih _ (by simp; omega) (by simpa using hn)]
    | add t =>
      simp [Body.old, Body.new] at ho hn
      simp only [List.map_cons, List.foldl_cons, Body.render]
      rw [show step x ⟨p, o, n, out⟩ ('+' :: t) = ⟨p, o, n - 1, out⟩ by simp [step]; omega]
      rw [ih _ (by simpa using ho) (by simp; omega)]
    | blank =>
      simp [Body.old, Body.new] at ho hn
      simp only [List.map_cons, List.foldl_cons, Body.render]
      rw [show step x ⟨p, o, n, out⟩ [] = ⟨p, o - 1, n - 1, out⟩ by simp [step]; omega]
      rw [ih _ (by simp; omega) (by simp; omega)]
    | noNl t =>
      simp [Body.old, Body.new] at ho hn
      simp only [List.map_cons, List.foldl_cons, Body.render]
      rw [show step x ⟨p, o, n, out⟩ ('\\' :: t) = ⟨p, o, n, out⟩ by
        by_cases h : o + n > 0
        · simp [step, h]
        · simp [step, h, outside, plusHdr, atHdr]]
      exact ih _ ho hn

/-- A line that is neither header leaves the state alone outside a hunk. -/
theorem quiet (x : Text) (st : St) (l : Line) (h1 : plusHdr.isPrefixOf l = false)
    (h2 : atHdr.isPrefixOf l = false) (h0 : st.o = 0 ∧ st.n = 0) : step x st l = st := by
  simp [step, h0, outside, h1, h2]

/-- A hunk adds its range under the current file and ends with no lines left. -/
theorem hunk_run (x : Text) (hx : Sound x) (h : Hunk) (hok : h.Ok) (p : Option Line)
    (out : List (Line × Nat × Nat)) :
    (x.header h :: h.body.map Body.render).foldl (step x) ⟨p, 0, 0, out⟩ =
      ⟨p, 0, 0, out ++ (match p with
        | some f => [(f, max h.ns 1, max h.ns 1 + (h.nl - 1))]
        | none => [])⟩ := by
  obtain ⟨r, hr⟩ := hx.header_at h
  have hp : plusHdr.isPrefixOf (x.header h) = false := by
    rw [hr]; simp [plusHdr, atHdr, List.isPrefixOf]
  have ha : atHdr.isPrefixOf (x.header h) = true := by
    rw [hr]; simp [atHdr, List.isPrefixOf]
  have hs : step x ⟨p, 0, 0, out⟩ (x.header h) =
      ⟨p, h.ol, h.nl, out ++ (match p with
        | some f => [(f, max h.ns 1, max h.ns 1 + (h.nl - 1))]
        | none => [])⟩ := by
    simp only [step, Nat.add_zero, Nat.lt_irrefl, ite_false, outside, hp, ha, ite_true,
      Bool.false_eq_true, hx.side_old, hx.side_new, Option.map_some, Option.getD_some]
    cases p <;> simp
  simp only [List.foldl_cons, hs]
  rw [body_run x h.body _ hok.1 hok.2]

/-- The hunks of one file, each in turn. -/
theorem hunks_run (x : Text) (hx : Sound x) (hs : List Hunk) (hok : ∀ h ∈ hs, h.Ok)
    (p : Option Line) (out : List (Line × Nat × Nat)) :
    (hs.flatMap (fun h => x.header h :: h.body.map Body.render)).foldl (step x) ⟨p, 0, 0, out⟩ =
      ⟨p, 0, 0, out ++ (match p with
        | some f => hs.map fun h => (f, max h.ns 1, max h.ns 1 + (h.nl - 1))
        | none => [])⟩ := by
  induction hs generalizing out with
  | nil => cases p <;> simp
  | cons h hs ih =>
    rw [List.flatMap_cons, List.foldl_append, hunk_run x hx h (hok h (by simp)),
      ih (fun h' hm => hok h' (by simp [hm]))]
    cases p <;> simp

/-- A file: its preamble passes, its `+++` line names it, its hunks follow. -/
theorem file_run (x : Text) (hx : Sound x) (f : File) (hok : f.Ok) (p : Option Line)
    (out : List (Line × Nat × Nat)) :
    (File.render x f).foldl (step x) ⟨p, 0, 0, out⟩ = ⟨f.path, 0, 0, out ++ ranges [f]⟩ := by
  obtain ⟨hpre, hpath, hh⟩ := hok
  have pre : ∀ ls : List Line, (∀ l ∈ ls, plusHdr.isPrefixOf l = false ∧ atHdr.isPrefixOf l = false) →
      ls.foldl (step x) ⟨p, 0, 0, out⟩ = ⟨p, 0, 0, out⟩ := by
    intro ls
    induction ls with
    | nil => intro _; rfl
    | cons l ls ih =>
      intro h
      have := h l (List.mem_cons_self ..)
      rw [List.foldl_cons, quiet x _ l this.1 this.2 ⟨rfl, rfl⟩]
      exact ih (fun l' hm => h l' (List.mem_cons_of_mem _ hm))
  have named : step x ⟨p, 0, 0, out⟩
      (plusHdr ++ (match f.path with | some q => bSlash ++ q | none => devNull)) =
      ⟨f.path, 0, 0, out⟩ := by
    have hpre' : ∀ t : Line, plusHdr.isPrefixOf (plusHdr ++ t) = true := by
      intro t; simp [plusHdr, List.isPrefixOf]
    simp only [step, Nat.add_zero, Nat.lt_irrefl, ite_false, outside, hpre', ite_true]
    have hd : ∀ t : Line, (plusHdr ++ t).drop 4 = t := by intro t; simp [plusHdr]
    rw [hd]
    cases hf : f.path with
    | none => simp [hx.trim_null]
    | some q =>
      rw [hx.trim_path q (hpath q hf)]
      have hne : bSlash ++ q ≠ devNull := by simp [bSlash, devNull]
      simp [hne, bSlash, List.isPrefixOf, devNull]
  unfold File.render
  rw [List.foldl_append, List.foldl_append, pre f.pre hpre, List.foldl_cons, named, List.foldl_nil,
    hunks_run x hx f.hunks hh f.path out]
  simp [ranges]
  cases f.path <;> simp

/-- On a well-formed diff `hunks` returns exactly each hunk's new-side lines,
under its own file, in order: a content line is never read as a header. -/
theorem hunks_render (x : Text) (hx : Sound x) (fs : List File) (hok : ∀ f ∈ fs, f.Ok) :
    hunks x (render x fs) = ranges fs := by
  have key : ∀ (fs : List File), (∀ f ∈ fs, f.Ok) → ∀ p out,
      ∃ q, (render x fs).foldl (step x) ⟨p, 0, 0, out⟩ = ⟨q, 0, 0, out ++ ranges fs⟩ := by
    intro fs
    induction fs with
    | nil => intro _ p out; exact ⟨p, by simp [render, ranges]⟩
    | cons f fs ih =>
      intro hok p out
      simp only [render, List.flatMap_cons, List.foldl_append] at ih ⊢
      rw [file_run x hx f (hok f (by simp))]
      obtain ⟨q, hq⟩ := ih (fun g hm => hok g (by simp [hm])) f.path (out ++ ranges [f])
      refine ⟨q, ?_⟩
      rw [hq]; simp [ranges, List.append_assoc]
  unfold hunks
  obtain ⟨q, hq⟩ := key fs hok none []
  rw [hq]
  simp

/-- The reader before the fix: every line read for its prefix first. -/
def oldHunks (x : Text) (lines : List Line) : List (Line × Nat × Nat) :=
  (lines.foldl (outside x) ⟨none, 0, 0, []⟩).out

/-- An added line `++ b/z` is written `+++ b/z`; read for its prefix, it named
a file `z`, and the next hunk of `a` was filed under it. -/
theorem content_read_as_header (x : Text) (hx : Sound x) :
    let h1 : Hunk := ⟨1, 0, 1, 1, [.add ['+', '+', ' ', 'b', '/', 'z']]⟩
    let h2 : Hunk := ⟨5, 0, 5, 1, [.add ['y']]⟩
    let f : File := ⟨[], some ['a'], [h1, h2]⟩
    f.Ok ∧ hunks x (render x [f]) = [(['a'], 1, 1), (['a'], 5, 5)] ∧
      oldHunks x (render x [f]) = [(['a'], 1, 1), (['z'], 5, 5)] := by
  intro h1 h2 f
  have ok : f.Ok := by
    refine ⟨by simp [f], ?_, ?_⟩
    · intro p hp; simp [f] at hp; subst hp; intro c hc; simp at hc; subst hc; decide
    · intro h hm; simp [f] at hm
      rcases hm with rfl | rfl <;> simp [Hunk.Ok, h1, h2, Body.old, Body.new]
  refine ⟨ok, ?_, ?_⟩
  · rw [hunks_render x hx [f] (by simpa using ok)]; simp [ranges, f, h1, h2]
  · obtain ⟨r1, e1⟩ := hx.header_at h1
    obtain ⟨r2, e2⟩ := hx.header_at h2
    have z : PathOk ['z'] := by intro c hc; simp at hc; subst hc; decide
    have a : PathOk ['a'] := by intro c hc; simp at hc; subst hc; decide
    have s1o := hx.side_old h1
    have s1n := hx.side_new h1
    have s2o := hx.side_old h2
    have s2n := hx.side_new h2
    have ta := hx.trim_path _ a
    have tz := hx.trim_path _ z
    rw [e1] at s1o s1n
    rw [e2] at s2o s2n
    simp only [atHdr, List.cons_append, List.nil_append, List.drop_succ_cons, List.drop_zero] at s1o s1n s2o s2n
    simp only [bSlash, List.cons_append, List.nil_append] at ta tz
    simp [oldHunks, render, File.render, f, h1, h2, e1, e2, outside, plusHdr, atHdr, bSlash,
      Body.render, List.isPrefixOf, s1o, s1n, s2o, s2n, ta, tz, devNull]

end Drsg.Hunks
