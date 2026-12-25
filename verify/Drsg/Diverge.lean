/-!
Where runs part: `branches_at`, `first_fork` and `Walk::split` in
`crates/dr-strange-replay/src/diverge.rs`, which `diverge`, `compare` and `diff`
tell a person where the runs of one task differ by.

A run is its name and the steps of its path after the task. The claims for the
first fork: it is none exactly when the runs are all the same
(`no_fork_iff_alike`); else every run shares the steps before it and some two
differ at it (`they_agree_until_the_fork`), and its branches hold every run once,
two in one branch exactly when they take the same step (`branches_split_the_runs`).
For the listing of every fork: each line is true of the runs it names
(`every_line_is_true`); two runs that differ are shown in two branches at the
first step they differ at (`runs_part_where_they_first_differ`); and following
the listing down, every run ends in one place, once (`no_run_is_lost`).
-/

namespace Drsg.Diverge

/-- A run: its name, and the steps of its path after the task. -/
structure Run where
  name : Nat
  steps : List Nat

/-- Runs that take one step, and the step, `none` where they have ended. -/
abbrev Branch := Option Nat × List Run

/-- `r` joins the branch of its step, or starts one. -/
def put (step : Option Nat) (r : Run) : List Branch → List Branch
  | [] => [(step, [r])]
  | b :: bs => if b.1 = step then (b.1, b.2 ++ [r]) :: bs else b :: put step r bs

/-- `branches_at`: the runs by the step they take at `i`, most runs first. -/
def branches (group : List Run) (i : Nat) : List Branch :=
  (group.foldl (fun bs r => put r.steps[i]? r bs) []).mergeSort
    fun a b => decide (b.2.length ≤ a.2.length)

/-- What makes `bs` the branches of `group` at `i`. -/
structure Splits (group : List Run) (i : Nat) (bs : List Branch) : Prop where
  all : (bs.flatMap (·.2)).Perm group
  step : ∀ b ∈ bs, b.2 ≠ [] ∧ ∀ r ∈ b.2, r.steps[i]? = b.1
  once : (bs.map (·.1)).Nodup

theorem put_mem {step : Option Nat} {r : Run} : ∀ {bs : List Branch} {s : Option Nat},
    s ∈ (put step r bs).map (·.1) ↔ s = step ∨ s ∈ bs.map (·.1)
  | [], s => by simp [put]
  | b :: bs, s => by
    rw [put]
    split
    · rename_i e
      subst e
      simp
    · simp only [List.map_cons, List.mem_cons, put_mem]
      constructor <;> rintro (h | h | h) <;> simp [h]

theorem Splits.put {group : List Run} {i : Nat} {bs : List Branch} (S : Splits group i bs)
    (r : Run) : Splits (group ++ [r]) i (Diverge.put r.steps[i]? r bs) := by
  have perm : ∀ bs : List Branch,
      ((Diverge.put r.steps[i]? r bs).flatMap (·.2)).Perm (bs.flatMap (·.2) ++ [r]) := by
    intro bs
    induction bs with
    | nil => simp [Diverge.put]
    | cons b bs ih =>
      rw [Diverge.put]
      split
      · simp only [List.flatMap_cons, List.append_assoc]
        exact List.perm_append_comm.append_left _
      · simp only [List.flatMap_cons, List.append_assoc]
        exact ih.append_left _
  have step : ∀ bs : List Branch, (∀ b ∈ bs, b.2 ≠ [] ∧ ∀ r ∈ b.2, r.steps[i]? = b.1) →
      ∀ b ∈ Diverge.put r.steps[i]? r bs, b.2 ≠ [] ∧ ∀ r ∈ b.2, r.steps[i]? = b.1 := by
    intro bs
    induction bs with
    | nil => intro _ b hb; simp only [Diverge.put, List.mem_singleton] at hb; subst hb; simp
    | cons a bs ih =>
      intro h b hb
      rw [Diverge.put] at hb
      have rest := fun b hb => h b (List.mem_cons_of_mem _ hb)
      split at hb
      · rename_i e
        rcases List.mem_cons.1 hb with rfl | hb
        · refine ⟨by simp, fun x hx => ?_⟩
          rcases List.mem_append.1 hx with hx | hx
          · exact (h a (List.mem_cons_self ..)).2 x hx
          · rw [List.mem_singleton.1 hx]; exact e.symm
        · exact rest b hb
      · rcases List.mem_cons.1 hb with rfl | hb
        · exact h b (List.mem_cons_self ..)
        · exact ih rest b hb
  have once : ∀ bs : List Branch, (bs.map (·.1)).Nodup →
      ((Diverge.put r.steps[i]? r bs).map (·.1)).Nodup := by
    intro bs
    induction bs with
    | nil => intro _; simp [Diverge.put]
    | cons a bs ih =>
      intro h
      rw [Diverge.put]
      split
      · exact h
      · rename_i ne
        obtain ⟨h1, h2⟩ := List.nodup_cons.1 h
        refine List.nodup_cons.2 ⟨fun m => ?_, ih h2⟩
        rcases put_mem.1 m with e | m
        · exact ne e
        · exact h1 m
  exact ⟨(perm bs).trans (S.all.append_right _), step bs S.step, once bs S.once⟩

theorem branches_splits (group : List Run) (i : Nat) : Splits group i (branches group i) := by
  have fold : ∀ (rest seen : List Run) (bs : List Branch), Splits seen i bs →
      Splits (seen ++ rest) i (rest.foldl (fun bs r => put r.steps[i]? r bs) bs) := by
    intro rest
    induction rest with
    | nil => intro seen bs S; simpa using S
    | cons r rest ih => intro seen bs S; simpa using ih _ _ (S.put r)
  have S := fold group [] [] ⟨.refl _, by simp, by simp⟩
  have p := List.mergeSort_perm (group.foldl (fun bs r => put r.steps[i]? r bs) [])
    fun a b => decide (b.2.length ≤ a.2.length)
  exact ⟨(p.flatMap_right _).trans S.all, fun b hb => S.step b (p.mem_iff.1 hb),
    ((p.map _).nodup_iff).2 S.once⟩

/-- Every run is in the branch of its step. -/
theorem Splits.find {group : List Run} {i : Nat} {bs : List Branch} (S : Splits group i bs)
    {r : Run} (h : r ∈ group) : ∃ b ∈ bs, r ∈ b.2 ∧ r.steps[i]? = b.1 := by
  obtain ⟨b, hb, hr⟩ := List.mem_flatMap.1 (S.all.mem_iff.2 h)
  exact ⟨b, hb, hr, (S.step b hb).2 r hr⟩

theorem Splits.sub {group : List Run} {i : Nat} {bs : List Branch} (S : Splits group i bs)
    {b : Branch} (hb : b ∈ bs) {r : Run} (hr : r ∈ b.2) : r ∈ group :=
  S.all.mem_iff.1 (List.mem_flatMap.2 ⟨b, hb, hr⟩)

/-- Where there are branches and not one alone, two runs take different steps. -/
theorem Splits.differ {group : List Run} {i : Nat} {bs : List Branch} (S : Splits group i bs)
    (ne : group ≠ []) (two : ∀ b, bs ≠ [b]) :
    ∃ r ∈ group, ∃ r' ∈ group, r.steps[i]? ≠ r'.steps[i]? := by
  match bs, S, two with
  | [], S, _ => exact (ne (by simpa using S.all.symm.eq_nil)).elim
  | [b], _, two => exact (two b rfl).elim
  | a :: b :: bs, S, _ =>
    have ha : a ∈ a :: b :: bs := List.mem_cons_self ..
    have hb : b ∈ a :: b :: bs := List.mem_cons_of_mem _ (List.mem_cons_self ..)
    obtain ⟨r, hr⟩ := List.exists_mem_of_ne_nil _ (S.step a ha).1
    obtain ⟨r', hr'⟩ := List.exists_mem_of_ne_nil _ (S.step b hb).1
    refine ⟨r, S.sub ha hr, r', S.sub hb hr', ?_⟩
    rw [(S.step a ha).2 r hr, (S.step b hb).2 r' hr']
    intro e
    have := (List.nodup_cons.1 S.once).1
    exact this (by simp [e])

/-- The runs share every step before `i`, and none has ended there. -/
def Agree (group : List Run) (i : Nat) : Prop :=
  (∀ r ∈ group, i ≤ r.steps.length) ∧
    ∀ r ∈ group, ∀ r' ∈ group, r.steps.take i = r'.steps.take i

theorem Agree.start (group : List Run) : Agree group 0 := ⟨fun _ _ => Nat.zero_le _, by simp⟩

theorem Agree.of {group part : List Run} {i : Nat} (A : Agree group i)
    (sub : ∀ r ∈ part, r ∈ group) : Agree part i :=
  ⟨fun r h => A.1 r (sub r h), fun r h r' h' => A.2 r (sub r h) r' (sub r' h')⟩

theorem Agree.next {group : List Run} {i s : Nat} (A : Agree group i)
    (same : ∀ r ∈ group, r.steps[i]? = some s) : Agree group (i + 1) := by
  refine ⟨fun r h => ?_, fun r h r' h' => ?_⟩
  · have := (List.getElem?_eq_some_iff.1 (same r h)).1
    omega
  · rw [List.take_add_one, List.take_add_one, same r h, same r' h', A.2 r h r' h']

theorem Agree.ended {group : List Run} {i : Nat} (A : Agree group i)
    (over : ∀ r ∈ group, r.steps[i]? = none) :
    ∀ r ∈ group, r.steps.length = i ∧ ∀ r' ∈ group, r.steps = r'.steps := by
  have len : ∀ r ∈ group, r.steps.length = i := fun r h =>
    Nat.le_antisymm (List.getElem?_eq_none_iff.1 (over r h)) (A.1 r h)
  refine fun r h => ⟨len r h, fun r' h' => ?_⟩
  have := A.2 r h r' h'
  rwa [List.take_of_length_le (by rw [len r h]; exact Nat.le_refl _),
    List.take_of_length_le (by rw [len r' h']; exact Nat.le_refl _)] at this

/-- `first_fork`: past each step all share, the first they do not. -/
def firstFork (group : List Run) : Nat → Nat → Option (Nat × List Branch)
  | 0, _ => none
  | fuel + 1, i =>
    match branches group i with
    | [(some _, _)] => firstFork group fuel (i + 1)
    | [(none, _)] => none
    | bs => some (i, bs)

/-- One step more than the longest run has. -/
def longest (group : List Run) : Nat := (group.map fun r => r.steps.length).sum + 1

theorem le_longest {group : List Run} {r : Run} (h : r ∈ group) :
    r.steps.length < longest group := by
  have : ∀ g : List Run, r ∈ g → r.steps.length ≤ (g.map fun r => r.steps.length).sum := by
    intro g
    induction g with
    | nil => intro h; cases h
    | cons a g ih =>
      intro h
      rw [List.map_cons, List.sum_cons]
      rcases List.mem_cons.1 h with rfl | h
      · omega
      · have := ih h; omega
  exact Nat.lt_succ_of_le (this group h)

/-- A branch alone holds every run. -/
theorem alone {group : List Run} {i : Nat} {b : Branch} (h : branches group i = [b]) :
    ∀ r ∈ group, r.steps[i]? = b.1 := by
  intro r hr
  obtain ⟨b', hb, _, e⟩ := (h ▸ branches_splits group i).find hr
  rw [e, List.mem_singleton.1 hb]

theorem firstFork_spec {group : List Run} (ne : group ≠ []) : ∀ (fuel i : Nat),
    Agree group i → (∀ r ∈ group, r.steps.length < i + fuel) →
    match firstFork group fuel i with
    | none => ∀ r ∈ group, ∀ r' ∈ group, r.steps = r'.steps
    | some (j, bs) => Agree group j ∧ bs = branches group j ∧
        ∃ r ∈ group, ∃ r' ∈ group, r.steps[j]? ≠ r'.steps[j]?
  | 0, i, A, h => by
    obtain ⟨r, hr⟩ := List.exists_mem_of_ne_nil _ ne
    have := A.1 r hr
    have := h r hr
    omega
  | fuel + 1, i, A, h => by
    have S := branches_splits group i
    rw [firstFork]
    match e : branches group i with
    | [(some s, rs)] =>
      exact firstFork_spec ne fuel (i + 1) (A.next (alone e)) (fun r hr => by
        have := h r hr; omega)
    | [(none, rs)] => exact fun r hr => (A.ended (alone e) r hr).2
    | [] => exact ⟨A, e.symm, (e ▸ S).differ ne (by simp)⟩
    | (none, _) :: b :: bs => exact ⟨A, e.symm, (e ▸ S).differ ne (by simp)⟩
    | (some _, _) :: b :: bs => exact ⟨A, e.symm, (e ▸ S).differ ne (by simp)⟩

/-- There is no first fork exactly when the runs are all the same. -/
theorem no_fork_iff_alike {group : List Run} (ne : group ≠ []) :
    firstFork group (longest group) 0 = none ↔ ∀ r ∈ group, ∀ r' ∈ group, r.steps = r'.steps := by
  have spec := firstFork_spec ne (longest group) 0 (.start group) (fun r h => by
    have := le_longest h; omega)
  constructor
  · intro e; rw [e] at spec; exact spec
  · intro same
    cases e : firstFork group (longest group) 0 with
    | none => rfl
    | some f =>
      rw [e] at spec
      obtain ⟨_, _, r, hr, r', hr', d⟩ := spec
      exact (d (by rw [same r hr r' hr'])).elim

/-- At the first fork, every run shares the steps before it, and two differ. -/
theorem they_agree_until_the_fork {group : List Run} (ne : group ≠ []) {i : Nat}
    {bs : List Branch} (h : firstFork group (longest group) 0 = some (i, bs)) :
    (∀ r ∈ group, ∀ r' ∈ group, r.steps.take i = r'.steps.take i) ∧
      ∃ r ∈ group, ∃ r' ∈ group, r.steps[i]? ≠ r'.steps[i]? := by
  have spec := firstFork_spec ne (longest group) 0 (.start group) (fun r h => by
    have := le_longest h; omega)
  rw [h] at spec
  exact ⟨spec.1.2, spec.2.2⟩

/-- Its branches hold every run once, none empty, the most runs first; two runs
are in one exactly when they take the same step. -/
theorem branches_split_the_runs (group : List Run) (i : Nat) :
    ((branches group i).flatMap (·.2)).Perm group ∧
      (branches group i).Pairwise (fun a b => b.2.length ≤ a.2.length ∧ a.1 ≠ b.1) ∧
      ∀ b ∈ branches group i, b.2 ≠ [] ∧ ∀ r ∈ group, (r.steps[i]? = b.1 ↔ ∃ r' ∈ b.2, r' = r) := by
  have S := branches_splits group i
  have keys : (branches group i).Pairwise fun a b => a.1 ≠ b.1 := List.pairwise_map.1 S.once
  refine ⟨S.all, List.Pairwise.and ?_ keys, fun b hb => ⟨(S.step b hb).1, fun r hr => ?_⟩⟩
  · refine (List.pairwise_mergeSort (le := fun a b : Branch => decide (b.2.length ≤ a.2.length))
      ?_ ?_ _).imp fun h => of_decide_eq_true h
    · intro a b c; simp; omega
    · intro a b; simp; omega
  · constructor
    · intro e
      obtain ⟨b', hb', hr', e'⟩ := S.find hr
      have : b' = b := by
        apply Classical.byContradiction
        intro n
        rcases List.pairwise_iff_getElem.1 keys with k
        obtain ⟨m, hm, rfl⟩ := List.getElem_of_mem hb
        obtain ⟨n', hn', rfl⟩ := List.getElem_of_mem hb'
        rcases Nat.lt_trichotomy m n' with l | l | l
        · exact k m n' hm hn' l (e.symm.trans e')
        · subst l; exact n rfl
        · exact k n' m hn' hm l (e'.symm.trans e)
      exact ⟨r, this ▸ hr', rfl⟩
    · rintro ⟨_, h, rfl⟩
      exact (S.step b hb).2 _ h

/-- What the listing says, a line at a time: the depth, then the line. -/
inductive Line where
  /-- `runs` stay together for `more` steps and end after `at`. -/
  | together (depth : Nat) (runs : List Run) (more : Nat) (at_ : Nat)
  /-- `runs` share `more` steps, then take `ways` branches at `at`. -/
  | fork (depth : Nat) (runs : List Run) (more : Nat) (at_ : Nat) (ways : Nat)
  /-- The runs of one branch at `at`. -/
  | branch (depth : Nat) (at_ : Nat) (b : Branch)

/-- Whether a branch is walked on: it has not ended, and has runs to compare. -/
def goesOn (b : Branch) : Bool := b.1.isSome && decide (1 < b.2.length)

/-- `Walk::split`: the runs walked on from `i`, agreeing since `start`. -/
def split : Nat → List Run → Nat → Nat → Nat → List Line
  | 0, _, _, _, _ => []
  | fuel + 1, group, start, i, depth =>
    match branches group i with
    | [(some _, _)] => split fuel group start (i + 1) depth
    | [(none, _)] => [.together depth group (i - start) i]
    | bs => .fork depth group (i - start) i bs.length :: bs.flatMap fun b =>
        .branch depth i b :: if goesOn b then split fuel b.2 (i + 1) (i + 1) (depth + 1) else []

/-- The listing `diverge` prints. -/
def listing (group : List Run) : List Line := split (longest group) group 0 0 0

/-- A branch's runs agree past the step they took. -/
theorem Splits.agree {group : List Run} {i : Nat} {bs : List Branch} (S : Splits group i bs)
    (A : Agree group i) {b : Branch} (hb : b ∈ bs) (on : goesOn b = true) :
    Agree b.2 (i + 1) := by
  obtain ⟨_ | s, rs⟩ := b
  · simp [goesOn] at on
  · exact (A.of fun r hr => S.sub hb hr).next (S.step _ hb).2

/-- What a claim about listings needs, at a step all share, at the end, and at a fork. -/
theorem split_cases {claim : List Run → Nat → List Line → Prop}
    (ended : ∀ group i start depth, group ≠ [] → Agree group i →
      (∀ r ∈ group, r.steps[i]? = none) → claim group i [.together depth group (i - start) i])
    (shared : ∀ group i s out, Agree group i → (∀ r ∈ group, r.steps[i]? = some s) →
      claim group (i + 1) out → claim group i out)
    (forked : ∀ group i start depth (rest : Branch → List Line), group ≠ [] → Agree group i →
      (∀ b, branches group i ≠ [b]) →
      (∀ b ∈ branches group i, goesOn b = true → claim b.2 (i + 1) (rest b)) →
      claim group i (.fork depth group (i - start) i (branches group i).length ::
        (branches group i).flatMap fun b =>
          .branch depth i b :: if goesOn b then rest b else [])) :
    ∀ (fuel : Nat) (group : List Run) (start i depth : Nat), group ≠ [] → Agree group i →
      (∀ r ∈ group, r.steps.length < i + fuel) →
      claim group i (split fuel group start i depth)
  | 0, group, start, i, depth, ne, A, h => by
    obtain ⟨r, hr⟩ := List.exists_mem_of_ne_nil _ ne
    have := A.1 r hr
    have := h r hr
    omega
  | fuel + 1, group, start, i, depth, ne, A, h => by
    have S := branches_splits group i
    have go := forked group i start depth
      (fun b => split fuel b.2 (i + 1) (i + 1) (depth + 1)) ne A
    have deeper : ∀ b ∈ branches group i, goesOn b = true →
        claim b.2 (i + 1) (split fuel b.2 (i + 1) (i + 1) (depth + 1)) := fun b hb on =>
      split_cases ended shared forked fuel b.2 (i + 1) (i + 1) (depth + 1) (S.step b hb).1
        (S.agree A hb on) (fun r hr => by have := h r (S.sub hb hr); omega)
    rw [split]
    match e : branches group i with
    | [(some s, rs)] =>
      exact shared group i s _ A (alone e) (split_cases ended shared forked fuel group start
        (i + 1) depth ne (A.next (alone e)) (fun r hr => by have := h r hr; omega))
    | [(none, rs)] => exact ended group i start depth ne A (alone e)
    | [] => rw [e] at go deeper; exact go (by simp) deeper
    | (none, _) :: b :: bs => rw [e] at go deeper; exact go (by simp) deeper
    | (some _, _) :: b :: bs => rw [e] at go deeper; exact go (by simp) deeper

/-- A claim of what is walked on from anywhere is one of the listing. -/
theorem split_all {claim : List Run → Nat → List Line → Prop} {group : List Run}
    (h : ∀ fuel start i depth, Agree group i →
      (∀ r ∈ group, r.steps.length < i + fuel) → claim group i (split fuel group start i depth)) :
    claim group 0 (listing group) :=
  h (longest group) 0 0 0 (.start group) fun r hr => by have := le_longest hr; omega

/-- What a line says of the runs it names. -/
def Line.True : Line → Prop
  | .together _ runs more at_ => more ≤ at_ ∧
      ∀ r ∈ runs, r.steps.length = at_ ∧ ∀ r' ∈ runs, r.steps = r'.steps
  | .fork _ runs more at_ ways => more ≤ at_ ∧ ways = (branches runs at_).length ∧
      (∀ r ∈ runs, ∀ r' ∈ runs, r.steps.take at_ = r'.steps.take at_) ∧
      ∃ r ∈ runs, ∃ r' ∈ runs, r.steps[at_]? ≠ r'.steps[at_]?
  | .branch _ at_ b => b.2 ≠ [] ∧ ∀ r ∈ b.2, r.steps[at_]? = b.1 ∧
      ∀ r' ∈ b.2, r.steps.take at_ = r'.steps.take at_

/-- Every line is true of the runs it names: those said to stay together are the
same to their end, those said to fork share each step before it and not the one
at it, and those of a branch took its step. -/
theorem every_line_is_true {group : List Run} (ne : group ≠ []) :
    ∀ l ∈ listing group, l.True := by
  refine split_all (claim := fun _ _ out => ∀ l ∈ out, l.True) fun fuel start i depth A h =>
    split_cases (claim := fun _ _ out => ∀ l ∈ out, l.True) ?_ ?_ ?_ fuel group start i depth ne A h
  · intro group i start depth _ A over l hl
    rw [List.mem_singleton.1 hl]
    exact ⟨Nat.sub_le _ _, A.ended over⟩
  · intro _ _ _ _ _ _ h; exact h
  · intro group i start depth rest ne A two deeper l hl
    have S := branches_splits group i
    rcases List.mem_cons.1 hl with rfl | hl
    · exact ⟨Nat.sub_le _ _, rfl, A.2, S.differ ne two⟩
    · obtain ⟨b, hb, hl⟩ := List.mem_flatMap.1 hl
      rcases List.mem_cons.1 hl with rfl | hl
      · exact ⟨(S.step b hb).1, fun r hr => ⟨(S.step b hb).2 r hr,
          fun r' hr' => A.2 r (S.sub hb hr) r' (S.sub hb hr')⟩⟩
      · split at hl
        · rename_i on; exact deeper b hb on l hl
        · cases hl

/-- Two runs that differ are listed in two branches of one fork, at the first
step they differ at. -/
theorem runs_part_where_they_first_differ {group : List Run} {r r' : Run} (hr : r ∈ group)
    (hr' : r' ∈ group) (d : r.steps ≠ r'.steps) :
    ∃ depth i b b', .branch depth i b ∈ listing group ∧ .branch depth i b' ∈ listing group ∧
      r ∈ b.2 ∧ r' ∈ b'.2 ∧ r.steps.take i = r'.steps.take i ∧
      r.steps[i]? = b.1 ∧ r'.steps[i]? = b'.1 ∧ b.1 ≠ b'.1 := by
  have ne : group ≠ [] := List.ne_nil_of_mem hr
  let claim := fun (group : List Run) (_ : Nat) (out : List Line) => r ∈ group → r' ∈ group →
    ∃ depth i b b', Line.branch depth i b ∈ out ∧ Line.branch depth i b' ∈ out ∧
      r ∈ b.2 ∧ r' ∈ b'.2 ∧ r.steps.take i = r'.steps.take i ∧
      r.steps[i]? = b.1 ∧ r'.steps[i]? = b'.1 ∧ b.1 ≠ b'.1
  refine split_all (claim := claim) (fun fuel start i depth A h =>
    split_cases (claim := claim) ?_ ?_ ?_ fuel group start i depth ne A h) hr hr'
  · intro group i start depth _ A over hr hr'
    exact (d ((A.ended over r hr).2 r' hr')).elim
  · intro _ _ _ _ _ _ h; exact h
  · intro group i start depth rest _ A _ deeper hr hr'
    have S := branches_splits group i
    obtain ⟨b, hb, mb, eb⟩ := S.find hr
    obtain ⟨b', hb', mb', eb'⟩ := S.find hr'
    have mem : ∀ {b}, b ∈ branches group i → ∀ l,
        l ∈ Line.branch depth i b :: (if goesOn b then rest b else []) →
        l ∈ Line.fork depth group (i - start) i (branches group i).length ::
          (branches group i).flatMap fun b =>
            .branch depth i b :: if goesOn b then rest b else [] :=
      fun hb l hl => List.mem_cons_of_mem _ (List.mem_flatMap.2 ⟨_, hb, hl⟩)
    by_cases e : b.1 = b'.1
    · have same : r' ∈ b.2 := by
        obtain ⟨x, hx, rfl⟩ :=
          (((branches_split_the_runs group i).2.2 b hb).2 r' hr').1 (eb'.trans e.symm)
        exact hx
      have on : goesOn b = true := by
        rw [goesOn, Bool.and_eq_true]
        refine ⟨?_, decide_eq_true ?_⟩
        · cases s : b.1 with
          | some _ => rfl
          | none =>
            exact (d (((A.of fun r hr => S.sub hb hr).ended (fun x hx => by
              rw [(S.step b hb).2 x hx, s]) r mb).2 r' same)).elim
        · match h : b.2 with
          | [] => rw [h] at mb; cases mb
          | [x] =>
            rw [h] at mb same
            exact (d (by rw [List.mem_singleton.1 mb, List.mem_singleton.1 same])).elim
          | _ :: _ :: _ => simp
      obtain ⟨dp, j, c, c', h1, h2, rest'⟩ := deeper b hb on mb same
      exact ⟨dp, j, c, c', mem hb _ (List.mem_cons_of_mem _ (by rw [ite_eq_left on]; exact h1)),
        mem hb _ (List.mem_cons_of_mem _ (by rw [ite_eq_left on]; exact h2)), rest'⟩
    · exact ⟨depth, i, b, b', mem hb _ (List.mem_cons_self ..), mem hb' _ (List.mem_cons_self ..),
        mb, mb', A.2 r hr r' hr', eb, eb', e⟩

/-- The runs whose story a line finishes: those it follows no further. -/
def Line.ends : Line → List Run
  | .together _ runs _ _ => runs
  | .fork .. => []
  | .branch _ _ b => if goesOn b then [] else b.2

/-- Followed down, the listing ends every run in one place, once. -/
theorem no_run_is_lost {group : List Run} (ne : group ≠ []) :
    ((listing group).flatMap Line.ends).Perm group := by
  let claim := fun (group : List Run) (_ : Nat) (out : List Line) =>
    (out.flatMap Line.ends).Perm group
  refine split_all (claim := claim) fun fuel start i depth A h =>
    split_cases (claim := claim) ?_ ?_ ?_ fuel group start i depth ne A h
  · intro group i start depth _ _ _
    simp [claim, Line.ends]
  · intro _ _ _ _ _ _ h; exact h
  · intro group i start depth rest _ _ _ deeper
    have S := branches_splits group i
    refine List.Perm.trans ?_ S.all
    simp only [List.flatMap_cons, Line.ends, List.nil_append]
    have each : ∀ bs : List Branch, (∀ b ∈ bs, goesOn b = true →
        ((rest b).flatMap Line.ends).Perm b.2) →
        ((bs.flatMap fun b => Line.branch depth i b :: if goesOn b then rest b else []).flatMap
          Line.ends).Perm (bs.flatMap (·.2)) := by
      intro bs
      induction bs with
      | nil => intro _; exact .refl _
      | cons b bs ih =>
        intro h
        rw [List.flatMap_cons, List.flatMap_append, List.flatMap_cons, List.flatMap_cons]
        refine List.Perm.append ?_ (ih fun b hb => h b (List.mem_cons_of_mem _ hb))
        by_cases on : goesOn b = true
        · simp only [Line.ends, on, ite_true, List.nil_append]
          exact h b (List.mem_cons_self ..) on
        · simp [Line.ends, on]
    exact each _ deeper

end Drsg.Diverge
