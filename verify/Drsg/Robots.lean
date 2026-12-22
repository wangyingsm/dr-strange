/-!
Which paths a `robots.txt` group permits: `matches` and `Robots::allows` in
`crates/dr-strange-web/src/fetch/robots.rs`.

A pattern is parts split on `*`, each `*` standing for any run of characters,
with an optional trailing `$` that pins the end of the path. The code walks the
parts greedily, taking the leftmost occurrence of each, and with a `$` after a
`*` checks the last part against the path's end. The rule whose pattern is
longest decides, an `Allow` winning a tie.

The claims: `matches` holds exactly where the pattern's parts occur in the path
in order, the first at its start, and with a `$` nothing after the last
(`matches_iff`); and a path is permitted exactly where every rule that matches
it is outweighed by an `Allow` at least as long that matches it too
(`allows_iff`). Before the fix to `$`, the last part was found leftmost and a
pattern was refused that the path matched (`leftmost_tail_refused`).
-/

namespace Drsg.Robots

set_option linter.unusedSimpArgs false

/-- Text, as the ASCII paths and patterns the fetcher compares. -/
abbrev Str := List Char

/-- A pattern's parts: `str::split('*')`. -/
def splitStar : Str → List Str
  | [] => [[]]
  | c :: cs =>
    if c = '*' then [] :: splitStar cs
    else match splitStar cs with
      | p :: ps => (c :: p) :: ps
      | [] => [[c]]

/-- A pattern without its trailing `$`, and whether it had one. -/
def strip (pat : Str) : Str × Bool :=
  if pat.getLast? = some '$' then (pat.dropLast, true) else (pat, false)

/-- `ps` occur in `s` in order, each after any gap, leaving `r` after the last. -/
inductive Reach : List Str → Str → Str → Prop
  | nil (s : Str) : Reach [] s s
  | cons (p : Str) (ps : List Str) (gap mid r : Str) :
      Reach ps mid r → Reach (p :: ps) (gap ++ p ++ mid) r

/-- What a pattern means: its first part starts the path, the others follow in
order with any gaps, and a `$` leaves nothing after the last. -/
def Spec (pat path : Str) : Prop :=
  match splitStar (strip pat).1 with
  | [] => False
  | p0 :: ps => ∃ mid r, path = p0 ++ mid ∧ Reach ps mid r ∧ ((strip pat).2 = true → r = [])

/-! ## The code -/

/-- What follows the leftmost occurrence of `p` in `s` (`str::find`). -/
def after (p : Str) : Str → Option Str
  | [] => if p.isPrefixOf [] then some [] else none
  | c :: t => if p.isPrefixOf (c :: t) then some ((c :: t).drop p.length) else after p t

/-- The walk over the parts: the first at the start, each later one leftmost,
an empty one skipped; what is left of the path. -/
def walk : Bool → List Str → Str → Option Str
  | _, [], s => some s
  | first, p :: ps, s =>
    if p.isEmpty then walk false ps s
    else if first then
      if p.isPrefixOf s then walk false ps (s.drop p.length) else none
    else match after p s with
      | some s' => walk false ps s'
      | none => none

/-- `b` ends with `a` (`str::ends_with`). -/
def endsWith (a b : Str) : Bool := a.reverse.isPrefixOf b.reverse

/-- `matches`. -/
def matchesPath (pat path : Str) : Bool :=
  let parts := splitStar (strip pat).1
  if (strip pat).2 && 2 ≤ parts.length then
    match walk true parts.dropLast path with
    | some rest =>
      decide ((parts.getLastD []).length ≤ rest.length) && endsWith (parts.getLastD []) path
    | none => false
  else match walk true parts path with
    | some rest => !(strip pat).2 || rest.isEmpty
    | none => false

/-- The longest match so far, and whether an `Allow` of that length matched. -/
def step : Option (Nat × Bool) → Nat × Bool → Option (Nat × Bool)
  | some (l, a), (len, allow) =>
    if l > len then some (l, a) else if l = len then some (len, a || allow) else some (len, allow)
  | none, (len, allow) => some (len, allow)

/-- `Robots::allows`: a rule is `(allow, pattern)`. -/
def allows (rules : List (Bool × Str)) (path : Str) : Bool :=
  match rules.foldl (fun b r => if matchesPath r.2 path then step b (r.2.length, r.1) else b) none with
  | none => true
  | some (_, a) => a

/-! ## Proofs -/

/-- `starts_with` is having the other as a prefix. -/
theorem isPrefixOf_iff (p s : Str) : p.isPrefixOf s = true ↔ ∃ t, s = p ++ t := by
  induction p generalizing s with
  | nil => simp [List.isPrefixOf]
  | cons a p ih =>
    cases s with
    | nil => simp [List.isPrefixOf]
    | cons b s =>
      simp only [List.isPrefixOf, Bool.and_eq_true, beq_iff_eq, ih, List.cons_append,
        List.cons.injEq]
      constructor
      · rintro ⟨rfl, t, rfl⟩; exact ⟨t, rfl, rfl⟩
      · rintro ⟨t, rfl, rfl⟩; exact ⟨rfl, t, rfl⟩

/-- `ends_with` is having the other as a suffix. -/
theorem endsWith_iff (a b : Str) : endsWith a b = true ↔ ∃ g, b = g ++ a := by
  rw [endsWith, isPrefixOf_iff]
  constructor
  · rintro ⟨t, ht⟩
    refine ⟨t.reverse, ?_⟩
    have := congrArg List.reverse ht
    simpa using this
  · rintro ⟨g, rfl⟩
    exact ⟨g.reverse, by simp⟩

/-- A text that starts with `p` continues with what dropping `p` leaves. -/
theorem drop_of_eq (p t : Str) : (p ++ t).drop p.length = t := by simp

/-- `after` finds an occurrence. -/
theorem after_some (p : Str) : ∀ s r, after p s = some r → ∃ g, s = g ++ p ++ r := by
  intro s
  induction s with
  | nil =>
    intro r h
    simp only [after] at h
    split at h
    · rename_i hp; cases h; obtain ⟨t, ht⟩ := (isPrefixOf_iff _ _).1 hp
      have hp0 : p = [] := (List.append_eq_nil_iff.1 ht.symm).1
      exact ⟨[], by simp [hp0]⟩
    · cases h
  | cons c t ih =>
    intro r h
    simp only [after] at h
    split at h
    · rename_i hp; cases h; obtain ⟨u, hu⟩ := (isPrefixOf_iff _ _).1 hp
      exact ⟨[], by rw [hu]; simp⟩
    · obtain ⟨g, hg⟩ := ih r h
      exact ⟨c :: g, by simp [hg]⟩

/-- `after` finds the leftmost occurrence, so what it leaves ends with what any
occurrence leaves. -/
theorem after_max (p : Str) : ∀ s r, after p s = some r →
    ∀ g m, s = g ++ p ++ m → ∃ x, r = x ++ m := by
  intro s
  induction s with
  | nil =>
    intro r h g m hs
    simp only [after] at h
    split at h
    · cases h
      have : m = [] := by
        have := congrArg List.length hs; simp at this; exact List.eq_nil_of_length_eq_zero (by omega)
      exact ⟨[], by simp [this]⟩
    · cases h
  | cons c t ih =>
    intro r h g m hs
    simp only [after] at h
    split at h
    · cases h
      have h1 : (c :: t).drop (g.length + p.length) = m := by
        rw [hs]; simp [List.append_assoc]
      have h2 : (c :: t).drop (g.length + p.length) = ((c :: t).drop p.length).drop g.length := by
        simp [List.drop_drop, Nat.add_comm]
      exact ⟨((c :: t).drop p.length).take g.length, by rw [← h1, h2, List.take_append_drop]⟩
    · cases g with
      | nil =>
        rename_i hp
        exact absurd ((isPrefixOf_iff _ _).2 ⟨m, by simpa using hs⟩) hp
      | cons d g =>
        simp only [List.cons_append, List.cons.injEq] at hs
        exact ih r h g m hs.2

/-- Where `after` finds nothing, `p` does not occur. -/
theorem after_none (p : Str) : ∀ s, after p s = none → ∀ g m, s ≠ g ++ p ++ m := by
  intro s
  induction s with
  | nil =>
    intro h g m hs
    simp only [after] at h
    split at h
    · cases h
    · rename_i hp
      have : g = [] ∧ p = [] := by
        have := congrArg List.length hs; simp at this
        exact ⟨List.eq_nil_of_length_eq_zero (by omega), List.eq_nil_of_length_eq_zero (by omega)⟩
      exact hp ((isPrefixOf_iff _ _).2 ⟨[], by simp [this.2]⟩)
  | cons c t ih =>
    intro h g m hs
    simp only [after] at h
    split at h
    · cases h
    · rename_i hp
      cases g with
      | nil => exact hp ((isPrefixOf_iff _ _).2 ⟨m, by simpa using hs⟩)
      | cons d g =>
        simp only [List.cons_append, List.cons.injEq] at hs
        exact ih h g m hs.2

/-- No parts leave the text as it is. -/
theorem reach_nil (s r : Str) : Reach [] s r ↔ r = s := by
  constructor
  · intro h; cases h; rfl
  · rintro rfl; exact .nil _

/-- A part, after some gap, then the rest. -/
theorem reach_cons (p : Str) (ps : List Str) (s r : Str) :
    Reach (p :: ps) s r ↔ ∃ gap mid, s = gap ++ p ++ mid ∧ Reach ps mid r := by
  constructor
  · intro h; cases h with
    | cons _ _ gap mid _ h => exact ⟨gap, mid, rfl, h⟩
  · rintro ⟨gap, mid, rfl, h⟩; exact .cons p ps gap mid r h

/-- What a walk leaves is a tail of where it started. -/
theorem reach_tail (ps : List Str) (s r : Str) (h : Reach ps s r) : ∃ x, s = x ++ r := by
  induction h with
  | nil s => exact ⟨[], rfl⟩
  | cons p ps gap mid r _ ih =>
    obtain ⟨x, rfl⟩ := ih
    exact ⟨gap ++ p ++ x, by simp⟩

/-- More text before the parts leaves as much after them, or more. -/
theorem reach_widen (ps : List Str) (mid r x : Str) (h : Reach ps mid r) :
    ∃ r', Reach ps (x ++ mid) r' ∧ ∃ y, r' = y ++ r := by
  cases h with
  | nil => exact ⟨x ++ mid, .nil _, x, rfl⟩
  | cons p ps gap mid' _ h =>
    exact ⟨r, by simpa [List.append_assoc] using Reach.cons p ps (x ++ gap) mid' r h, [], rfl⟩

/-- Parts in two runs: the first run, then the second from where it left off. -/
theorem reach_append (as bs : List Str) (s r : Str) :
    Reach (as ++ bs) s r ↔ ∃ m, Reach as s m ∧ Reach bs m r := by
  induction as generalizing s with
  | nil => simp [reach_nil]
  | cons a as ih =>
    simp only [List.cons_append, reach_cons, ih]
    constructor
    · rintro ⟨gap, mid, rfl, m, h1, h2⟩; exact ⟨m, ⟨gap, mid, rfl, h1⟩, h2⟩
    · rintro ⟨m, ⟨gap, mid, rfl, h1⟩, h2⟩; exact ⟨gap, mid, rfl, m, h1, h2⟩

/-- The walk after the first part finds the parts, leaving the most any
placement of them leaves. -/
theorem walk_later (ps : List Str) : ∀ s,
    (∀ r, walk false ps s = some r → Reach ps s r ∧ ∀ r', Reach ps s r' → ∃ x, r = x ++ r') ∧
    (walk false ps s = none → ∀ r', ¬ Reach ps s r') := by
  induction ps with
  | nil =>
    intro s
    refine ⟨fun r h => ?_, fun h => by simp [walk] at h⟩
    simp only [walk, Option.some.injEq] at h; subst h
    exact ⟨.nil _, fun r' h' => ⟨[], by rw [(reach_nil _ _).1 h']; rfl⟩⟩
  | cons p ps ih =>
    intro s
    by_cases hp : p.isEmpty = true
    · have hp0 : p = [] := List.isEmpty_iff.1 hp
      subst hp0
      have hw : walk false ([] :: ps) s = walk false ps s := by simp [walk]
      rw [hw]
      obtain ⟨ihs, ihn⟩ := ih s
      refine ⟨fun r h => ⟨(reach_cons _ _ _ _).2 ⟨[], s, by simp, (ihs r h).1⟩, ?_⟩, ?_⟩
      · intro r' h'
        obtain ⟨gap, mid, hs, h'⟩ := (reach_cons _ _ _ _).1 h'
        obtain ⟨r'', hr'', y, rfl⟩ := reach_widen ps mid r' gap h'
        simp only [List.append_nil] at hs
        rw [← hs] at hr''
        obtain ⟨x, hx⟩ := (ihs r h).2 _ hr''
        exact ⟨x ++ y, by simp [hx]⟩
      · intro h r' h'
        obtain ⟨gap, mid, hs, h'⟩ := (reach_cons _ _ _ _).1 h'
        obtain ⟨r'', hr'', _⟩ := reach_widen ps mid r' gap h'
        simp only [List.append_nil] at hs
        rw [← hs] at hr''
        exact ihn h r'' hr''
    · have hw : walk false (p :: ps) s =
          match after p s with
          | some s' => walk false ps s'
          | none => none := by simp [walk, hp]
      rw [hw]
      cases ha : after p s with
      | none =>
        refine ⟨fun r h => absurd h (by simp), fun _ r' h' => ?_⟩
        obtain ⟨gap, mid, hs, _⟩ := (reach_cons _ _ _ _).1 h'
        exact after_none p s ha gap mid hs
      | some s' =>
        obtain ⟨ihs, ihn⟩ := ih s'
        obtain ⟨g, hg⟩ := after_some p s s' ha
        refine ⟨fun r h => ⟨(reach_cons _ _ _ _).2 ⟨g, s', hg, (ihs r h).1⟩, ?_⟩, ?_⟩
        · intro r' h'
          obtain ⟨gap, mid, hs, h'⟩ := (reach_cons _ _ _ _).1 h'
          obtain ⟨x, hx⟩ := after_max p s s' ha gap mid hs
          obtain ⟨r'', hr'', y, rfl⟩ := reach_widen ps mid r' x h'
          rw [← hx] at hr''
          obtain ⟨z, hz⟩ := (ihs r h).2 _ hr''
          exact ⟨z ++ y, by simp [hz]⟩
        · intro h r' h'
          obtain ⟨gap, mid, hs, h'⟩ := (reach_cons _ _ _ _).1 h'
          obtain ⟨x, hx⟩ := after_max p s s' ha gap mid hs
          obtain ⟨r'', hr'', _⟩ := reach_widen ps mid r' x h'
          rw [← hx] at hr''
          exact ihn h r'' hr''

/-- The whole walk: the first part at the start, then as `walk_later`. -/
theorem walk_first (p0 : Str) (ps : List Str) (path : Str) :
    (∀ r, walk true (p0 :: ps) path = some r → ∃ mid, path = p0 ++ mid ∧ Reach ps mid r ∧
      ∀ mid' r', path = p0 ++ mid' → Reach ps mid' r' → ∃ x, r = x ++ r') ∧
    (walk true (p0 :: ps) path = none → ∀ mid r', path = p0 ++ mid → ¬ Reach ps mid r') := by
  by_cases hp : p0.isEmpty = true
  · have hp0 : p0 = [] := List.isEmpty_iff.1 hp
    subst hp0
    have hw : walk true ([] :: ps) path = walk false ps path := by simp [walk]
    rw [hw]
    obtain ⟨ihs, ihn⟩ := walk_later ps path
    refine ⟨fun r h => ⟨path, rfl, (ihs r h).1, fun mid' r' hm h' => ?_⟩, fun h mid r' hm => ?_⟩
    · simp only [List.nil_append] at hm; subst hm; exact (ihs r h).2 r' h'
    · simp only [List.nil_append] at hm; subst hm; exact ihn h r'
  · have hw : walk true (p0 :: ps) path =
        if p0.isPrefixOf path then walk false ps (path.drop p0.length) else none := by
      simp [walk, hp]
    rw [hw]
    split
    · rename_i hpre
      obtain ⟨u, rfl⟩ := (isPrefixOf_iff _ _).1 hpre
      rw [drop_of_eq]
      obtain ⟨ihs, ihn⟩ := walk_later ps u
      refine ⟨fun r h => ⟨u, rfl, (ihs r h).1, fun mid' r' hm h' => ?_⟩, fun h mid r' hm => ?_⟩
      · have := List.append_cancel_left hm; subst this; exact (ihs r h).2 r' h'
      · have := List.append_cancel_left hm; subst this; exact ihn h r'
    · rename_i hpre
      refine ⟨fun r h => absurd h (by simp), fun _ mid r' hm _ => hpre ((isPrefixOf_iff _ _).2 ⟨mid, hm⟩)⟩

/-- A pattern always has a first part. -/
theorem splitStar_cons (s : Str) : ∃ p ps, splitStar s = p :: ps := by
  induction s with
  | nil => exact ⟨[], [], rfl⟩
  | cons c cs ih =>
    obtain ⟨p, ps, h⟩ := ih
    by_cases hc : c = '*'
    · exact ⟨[], splitStar cs, by simp [splitStar, hc]⟩
    · exact ⟨c :: p, ps, by simp [splitStar, hc, h]⟩

/-- A tail of the path, at least as long as `b`, ends with `b` where the path does. -/
theorem tail_ends (y rest g b : Str) (h1 : y ++ rest = g ++ b) (hl : b.length ≤ rest.length) :
    ∃ g', rest = g' ++ b := by
  rcases List.append_eq_append_iff.1 h1 with ⟨a', _, h⟩ | ⟨c', _, h⟩
  · exact ⟨a', h⟩
  · have : c' = [] := by
      have := congrArg List.length h; simp at this
      exact List.eq_nil_of_length_eq_zero (by omega)
    subst this; exact ⟨[], by simp_all⟩

/-- `matches` holds exactly where the pattern's parts occur in the path in
order, the first at its start, and with a `$` nothing after the last. -/
theorem matches_iff (pat path : Str) : matchesPath pat path = true ↔ Spec pat path := by
  unfold matchesPath Spec
  obtain ⟨p0, ps, hs⟩ := splitStar_cons (strip pat).1
  rw [hs]
  generalize (strip pat).2 = A
  by_cases hc : (A && decide (2 ≤ (p0 :: ps).length)) = true
  · simp only [hc, ite_true]
    have hA : A = true := by simp at hc; exact hc.1
    have hne : ps ≠ [] := by
      intro h; subst h; simp at hc
    obtain ⟨L, b, rfl⟩ : ∃ L b, ps = L ++ [b] := by
      rcases List.eq_nil_or_concat ps with h | ⟨L, b, h⟩
      · exact absurd h hne
      · exact ⟨L, b, by simpa using h⟩
    have hd : (p0 :: (L ++ [b])).dropLast = p0 :: L := by
      rw [← List.cons_append, List.dropLast_concat]
    have hl : (p0 :: (L ++ [b])).getLastD [] = b := by
      rw [← List.cons_append, List.getLastD_eq_getLast?, List.getLast?_concat]; rfl
    rw [hd, hl]
    obtain ⟨ws, wn⟩ := walk_first p0 L path
    cases hw : walk true (p0 :: L) path with
    | none =>
      simp only [Bool.false_eq_true, false_iff]
      rintro ⟨mid, r, hp, hr, _⟩
      obtain ⟨m, hm, _⟩ := (reach_append _ _ _ _).1 hr
      exact wn hw mid m hp hm
    | some rest =>
      obtain ⟨mid0, hp0, hr0, hmax⟩ := ws rest hw
      simp only [Bool.and_eq_true, decide_eq_true_eq, endsWith_iff]
      constructor
      · rintro ⟨hlen, g, hg⟩
        obtain ⟨x, hx⟩ := reach_tail L mid0 rest hr0
        obtain ⟨g', hg'⟩ := tail_ends (p0 ++ x) rest g b (by rw [← hg, hp0, hx]; simp) hlen
        refine ⟨mid0, [], hp0, (reach_append _ _ _ _).2 ⟨rest, hr0, ?_⟩, fun _ => rfl⟩
        exact (reach_cons _ _ _ _).2 ⟨g', [], by simp [hg'], .nil _⟩
      · rintro ⟨mid, r, hp, hr, hr'⟩
        have r0 := hr' hA; subst r0
        obtain ⟨m, hm, hb⟩ := (reach_append _ _ _ _).1 hr
        obtain ⟨g, mid', hgm, hb⟩ := (reach_cons _ _ _ _).1 hb
        have hm' := (reach_nil _ _).1 hb; subst hm'
        simp only [List.append_nil] at hgm
        obtain ⟨x, hx⟩ := hmax mid m hp hm
        obtain ⟨y, hy⟩ := reach_tail L mid0 rest hr0
        refine ⟨by rw [hx, hgm]; simp; omega, p0 ++ y ++ x ++ g, ?_⟩
        rw [hp0, hy, hx, hgm]; simp
  · simp only [hc, Bool.false_eq_true, ite_false]
    obtain ⟨ws, wn⟩ := walk_first p0 ps path
    cases hw : walk true (p0 :: ps) path with
    | none =>
      simp only [Bool.false_eq_true, false_iff]
      rintro ⟨mid, r, hp, hr, _⟩
      exact wn hw mid r hp hr
    | some rest =>
      obtain ⟨mid0, hp0, hr0, _⟩ := ws rest hw
      simp only [Bool.or_eq_true, Bool.not_eq_true', List.isEmpty_iff]
      constructor
      · intro h
        refine ⟨mid0, rest, hp0, hr0, fun hA => ?_⟩
        rcases h with h | h
        · rw [hA] at h; cases h
        · exact h
      · rintro ⟨mid, r, hp, hr, hr'⟩
        cases A with
        | false => exact Or.inl rfl
        | true =>
          right
          have hps : ps = [] := by
            cases ps with
            | nil => rfl
            | cons _ _ => simp at hc
          subst hps
          have e1 := (reach_nil _ _).1 hr
          have e2 := (reach_nil _ _).1 hr0
          rw [hp] at hp0
          have := List.append_cancel_left hp0
          rw [e2, ← this, ← e1]; exact hr' rfl

/-! ### The longest match -/

/-- The longest-match fold over the matching rules alone. -/
theorem fold_matching (rules : List (Bool × Str)) (path : Str) (st : Option (Nat × Bool)) :
    rules.foldl (fun b r => if matchesPath r.2 path then step b (r.2.length, r.1) else b) st =
      ((rules.filter (fun r => matchesPath r.2 path)).map (fun r => (r.2.length, r.1))).foldl step st := by
  induction rules generalizing st with
  | nil => rfl
  | cons r rs ih =>
    by_cases h : matchesPath r.2 path = true
    · simp [List.filter, h, ih]
    · simp [List.filter, h, ih]

/-- What the fold holds of the lengths seen: their longest, and whether an
`Allow` was that long. -/
def Summary (xs : List (Nat × Bool)) : Option (Nat × Bool) → Prop
  | none => xs = []
  | some (l, a) => (∀ y ∈ xs, y.1 ≤ l) ∧ (∃ y ∈ xs, y.1 = l) ∧ (a = true ↔ ∃ y ∈ xs, y.2 = true ∧ y.1 = l)

/-- One step of the fold keeps the summary. -/
theorem summary_step (xs : List (Nat × Bool)) (b : Option (Nat × Bool)) (y : Nat × Bool)
    (h : Summary xs b) : Summary (y :: xs) (step b y) := by
  obtain ⟨len, allow⟩ := y
  cases b with
  | none =>
    simp only [Summary] at h; subst h
    simp [step, Summary]
  | some la =>
    obtain ⟨l, a⟩ := la
    obtain ⟨hle, ⟨z, hz, hzl⟩, ha⟩ := h
    simp only [step]
    split
    · rename_i hgt
      refine ⟨?_, ⟨z, List.mem_cons_of_mem _ hz, hzl⟩, ?_⟩
      · intro w hw; rcases List.mem_cons.1 hw with rfl | hw
        · simp; omega
        · exact hle w hw
      · rw [ha]; constructor
        · rintro ⟨w, hw, h1, h2⟩; exact ⟨w, List.mem_cons_of_mem _ hw, h1, h2⟩
        · rintro ⟨w, hw, h1, h2⟩; rcases List.mem_cons.1 hw with rfl | hw
          · simp at h2; omega
          · exact ⟨w, hw, h1, h2⟩
    · split
      · rename_i _ heq; subst heq
        refine ⟨?_, ⟨(l, allow), List.mem_cons_self .., rfl⟩, ?_⟩
        · intro w hw; rcases List.mem_cons.1 hw with rfl | hw
          · simp
          · exact hle w hw
        · simp only [Bool.or_eq_true, ha, List.mem_cons, exists_eq_or_imp]
          constructor
          · rintro (h | h)
            · exact Or.inr h
            · exact Or.inl (by simp [h])
          · rintro (⟨h, _⟩ | h)
            · exact Or.inr h
            · exact Or.inl h
      · rename_i hgt hne
        have hlt : l < len := by omega
        refine ⟨?_, ⟨(len, allow), List.mem_cons_self .., rfl⟩, ?_⟩
        · intro w hw; rcases List.mem_cons.1 hw with rfl | hw
          · simp
          · have := hle w hw; omega
        · simp only [List.mem_cons, exists_eq_or_imp, and_true]
          constructor
          · exact Or.inl
          · rintro (h | ⟨w, hw, _, h2⟩)
            · exact h
            · have := hle w hw; omega

/-- The fold summarises every matching rule. -/
theorem summary_fold (xs : List (Nat × Bool)) : Summary xs (xs.foldl step none) := by
  rw [List.foldl_eq_foldr_reverse]
  have key : ∀ ys : List (Nat × Bool), Summary ys (ys.foldr (fun y b => step b y) none) := by
    intro ys
    induction ys with
    | nil => rfl
    | cons y ys ih => exact summary_step ys _ y ih
  have h := key xs.reverse
  cases hb : xs.reverse.foldr (fun y b => step b y) none with
  | none => rw [hb] at h; simp only [Summary] at h ⊢; exact List.reverse_eq_nil_iff.1 h
  | some la =>
    obtain ⟨l, a⟩ := la
    rw [hb] at h
    simpa [Summary, List.mem_reverse] using h

/-- A path is permitted exactly where every rule matching it is matched by an
`Allow` at least as long: the longest match decides, and a tie goes to `Allow`. -/
theorem allows_iff (rules : List (Bool × Str)) (path : Str) :
    allows rules path = true ↔ ∀ r ∈ rules, matchesPath r.2 path = true →
      ∃ a ∈ rules, a.1 = true ∧ matchesPath a.2 path = true ∧ r.2.length ≤ a.2.length := by
  unfold allows
  rw [fold_matching]
  generalize hms : (rules.filter (fun r => matchesPath r.2 path)).map (fun r => (r.2.length, r.1)) = ms
  have mem : ∀ y, y ∈ ms ↔ ∃ r ∈ rules, matchesPath r.2 path = true ∧ (r.2.length, r.1) = y := by
    intro y; rw [← hms]; simp [List.mem_map, List.mem_filter, and_assoc]
  have hs := summary_fold ms
  cases hb : ms.foldl step none with
  | none =>
    rw [hb] at hs; simp only [Summary] at hs; subst hs
    simp only [true_iff]
    intro r hr hm
    exact absurd ((mem _).2 ⟨r, hr, hm, rfl⟩) (by simp)
  | some la =>
    obtain ⟨l, a⟩ := la
    rw [hb] at hs
    obtain ⟨hle, ⟨z, hz, hzl⟩, ha⟩ := hs
    simp only
    rw [ha]
    constructor
    · rintro ⟨w, hw, h1, h2⟩ r hr hm
      obtain ⟨q, hq, hqm, rfl⟩ := (mem w).1 hw
      refine ⟨q, hq, h1, hqm, ?_⟩
      have := hle _ ((mem _).2 ⟨r, hr, hm, rfl⟩)
      simp at this h2; omega
    · intro h
      obtain ⟨q, hq, hqm, rfl⟩ := (mem z).1 hz
      obtain ⟨w, hw, h1, h2, h3⟩ := h q hq hqm
      have := hle _ ((mem _).2 ⟨w, hw, h2, rfl⟩)
      exact ⟨(w.2.length, w.1), (mem _).2 ⟨w, hw, h2, rfl⟩, h1, by simp at hzl ⊢; omega⟩

/-- The walk before the fix to `$`: the last part, too, found leftmost. -/
def leftmostMatches (pat path : Str) : Bool :=
  match walk true (splitStar (strip pat).1) path with
  | some rest => !(strip pat).2 || rest.isEmpty
  | none => false

/-- `/*b$` matches `/bab`, which ends in `b`, but the leftmost `b` left `ab`
after it and the old walk refused it. -/
theorem leftmost_tail_refused :
    leftmostMatches ['/', '*', 'b', '$'] ['/', 'b', 'a', 'b'] = false ∧
      Spec ['/', '*', 'b', '$'] ['/', 'b', 'a', 'b'] :=
  ⟨by decide, (matches_iff _ _).1 (by decide)⟩

end Drsg.Robots
