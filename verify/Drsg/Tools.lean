/-!
Which tool a name means: `names_tool` in `crates/dr-strange-replay/src/tools.rs`,
which matches the name an agent gave the model (`mcp__fs__read`) to a call an
MCP server is asked to answer (server `fs`, tool `read`), and so decides which
recorded result a replay serves.

The claim: a name is a call's exactly when it is the tool's own name, or ends in
the tool with the server before it as a whole segment, a separator on each side
or the name's start before it (`names_iff`). So the forms agents write are all
matched (`agents_forms`).

Two readers before this one were wrong, one each way. The first asked only that
the server appear anywhere, and `offsite_read` was `fs`'s
(`anywhere_took_a_part`). The second went over the server's occurrences as
`match_indices` finds them, each past the end of the last, and missed a whole
segment that starts inside an earlier occurrence (`overlap_was_missed`).

What a name does not settle: a server's name may itself hold a separator, and
then two servers can both be a whole segment of one name (`two_servers`).
-/

namespace Drsg.Tools

/-- A name. -/
abbrev Name := List Char

/-- `_`, `.`, `-` or `/`. -/
def isSep (c : Char) : Bool := c == '_' || c == '.' || c == '-' || c == '/'

/-- `starts_with(SEP)`. -/
def startsSep (l : Name) : Bool := l.head?.any isSep

/-- `ends_with(SEP)`. -/
def endsSep (l : Name) : Bool := l.getLast?.any isSep

/-! ## The code -/

/-- `strip_prefix`. -/
def stripPrefix (p l : Name) : Option Name := if p.isPrefixOf l then some (l.drop p.length) else none

/-- `strip_suffix`. -/
def stripSuffix (s l : Name) : Option Name :=
  if s.isSuffixOf l then some (l.take (l.length - s.length)) else none

/-- Whether the server, at this place in the prefix, is a whole segment. -/
def whole (server before rest : Name) : Bool :=
  (before.isEmpty || endsSep before) && (stripPrefix server rest).any startsSep

/-- Whether it is one at some character of `rest`, `before` being what precedes it. -/
def somewhere (server before : Name) : Name → Bool
  | [] => false
  | c :: rest => whole server before (c :: rest) || somewhere server (before ++ [c]) rest

/-- `names_tool`. -/
def names (server tool name : Name) : Bool :=
  if name = tool then true
  else match stripSuffix tool name with
    | none => false
    | some pre => endsSep pre && !server.isEmpty && somewhere server [] pre

/-! ## Proofs -/

/-- What `stripPrefix` returns is what follows the prefix. -/
theorem stripPrefix_eq {p l r : Name} : stripPrefix p l = some r ↔ l = p ++ r := by
  unfold stripPrefix
  constructor
  · intro h
    split at h
    · next hp =>
      obtain ⟨t, rfl⟩ := List.isPrefixOf_iff_prefix.mp hp
      simp at h; rw [h]
    · simp at h
  · rintro rfl
    simp [List.isPrefixOf_iff_prefix]

/-- What `stripSuffix` returns is what precedes the suffix. -/
theorem stripSuffix_eq {s l r : Name} : stripSuffix s l = some r ↔ l = r ++ s := by
  unfold stripSuffix
  constructor
  · intro h
    split at h
    · next hs =>
      obtain ⟨t, rfl⟩ := List.isSuffixOf_iff_suffix.mp hs
      simp at h; rw [h]
    · simp at h
  · rintro rfl
    simp [List.isSuffixOf_iff_suffix]

/-- A place is a whole segment when a separator, or nothing, precedes the
server and a separator follows it. -/
theorem whole_iff {server before rest : Name} : whole server before rest = true ↔
    (before = [] ∨ endsSep before = true) ∧ ∃ b, rest = server ++ b ∧ startsSep b = true := by
  simp only [whole, Bool.and_eq_true, Bool.or_eq_true, List.isEmpty_iff]
  refine and_congr Iff.rfl ?_
  constructor
  · intro h
    cases hs : stripPrefix server rest with
    | none => simp [hs] at h
    | some b => exact ⟨b, stripPrefix_eq.mp hs, by simpa [hs] using h⟩
  · rintro ⟨b, hb, hs⟩
    simp [stripPrefix_eq.mpr hb, hs]

/-- The search finds the server wherever it is a whole segment, and only there. -/
theorem somewhere_iff {server : Name} (hne : server ≠ []) (rest : Name) : ∀ before,
    somewhere server before rest = true ↔ ∃ a b, rest = a ++ server ++ b ∧
      (before ++ a = [] ∨ endsSep (before ++ a) = true) ∧ startsSep b = true := by
  induction rest with
  | nil =>
    intro before
    simp [somewhere, hne]
  | cons c rest ih =>
    intro before
    simp only [somewhere, Bool.or_eq_true, whole_iff, ih]
    constructor
    · rintro (⟨h, b, hb, hs⟩ | ⟨a, b, hr, h, hs⟩)
      · exact ⟨[], b, by simpa using hb, by simpa using h, hs⟩
      · exact ⟨c :: a, b, by simp [hr], by simpa using h, hs⟩
    · rintro ⟨a, b, hr, h, hs⟩
      cases a with
      | nil => exact .inl ⟨by simpa using h, b, by simpa using hr, hs⟩
      | cons d a =>
        simp only [List.cons_append, List.cons.injEq] at hr
        obtain ⟨rfl, hr⟩ := hr
        exact .inr ⟨a, b, by simpa using hr, by simpa using h, hs⟩

/-- A name is a call's exactly when it is the tool's own, or the tool after the
server as a whole segment: `a`, the server, `b`, the tool, where `a` is empty or
ends in a separator and `b` starts and ends in one. -/
theorem names_iff (server tool name : Name) : names server tool name = true ↔
    name = tool ∨ (server ≠ [] ∧ ∃ a b, name = a ++ server ++ b ++ tool ∧
      (a = [] ∨ endsSep a = true) ∧ startsSep b = true ∧ endsSep b = true) := by
  have last : ∀ {x b : Name}, startsSep b = true → endsSep (x ++ b) = endsSep b := by
    intro x b hb
    cases b with
    | nil => simp [startsSep] at hb
    | cons c b => simp [endsSep, List.getLast?_append, List.getLast?_cons]
  unfold names
  by_cases he : name = tool
  · simp [he]
  simp only [he, ite_false, false_or]
  constructor
  · intro h
    cases hs : stripSuffix tool name with
    | none => simp [hs] at h
    | some pre =>
      simp only [hs, Bool.and_eq_true, Bool.not_eq_true', List.isEmpty_eq_false_iff] at h
      obtain ⟨⟨hend, hne⟩, hw⟩ := h
      obtain ⟨a, b, rfl, ha, hb⟩ := (somewhere_iff hne pre []).mp hw
      exact ⟨hne, a, b, stripSuffix_eq.mp hs, by simpa using ha, hb, by rwa [last hb] at hend⟩
  · rintro ⟨hne, a, b, hn, ha, hb, hend⟩
    have hs : stripSuffix tool name = some (a ++ server ++ b) := stripSuffix_eq.mpr hn
    simp only [hs, Bool.and_eq_true, Bool.not_eq_true', List.isEmpty_eq_false_iff]
    exact ⟨⟨by rwa [last hb], hne⟩, (somewhere_iff hne _ []).mpr ⟨a, b, rfl, by simpa using ha, hb⟩⟩

/-- The forms agents write are matched, whatever the server and the tool:
the tool alone, `mcp__server__tool`, and the server, a separator, the tool. -/
theorem agents_forms (server tool : Name) (hne : server ≠ []) :
    names server tool tool = true ∧
    names server tool ("mcp__".toList ++ server ++ "__".toList ++ tool) = true ∧
    ∀ c, isSep c = true → names server tool (server ++ [c] ++ tool) = true := by
  refine ⟨(names_iff ..).mpr (.inl rfl), (names_iff ..).mpr (.inr ⟨hne, "mcp__".toList, "__".toList,
    rfl, .inr (by decide), by decide, by decide⟩), fun c hc => (names_iff ..).mpr (.inr ⟨hne, [], [c],
    by simp, .inl rfl, by simpa [startsSep] using hc, by simpa [endsSep] using hc⟩)⟩

/-! ## What went wrong, and what a name does not settle -/

/-- The first reader: the server anywhere before the tool. -/
def anywhere (server tool name : Name) : Bool :=
  if name = tool then true
  else match stripSuffix tool name with
    | none => false
    | some pre => endsSep pre && (List.range (pre.length + 1)).any fun i => server.isPrefixOf (pre.drop i)

/-- It took `offsite_read` for the `read` of a server `fs`. -/
theorem anywhere_took_a_part :
    anywhere "fs".toList "read".toList "offsite_read".toList = true ∧
      names "fs".toList "read".toList "offsite_read".toList = false := by decide

/-- The second reader's search: `match_indices`, each match past the last one's
end, so `skip` characters are passed over after one. -/
def past (server before : Name) (skip : Nat) : Name → Bool
  | [] => false
  | c :: rest =>
    if skip = 0 ∧ server.isPrefixOf (c :: rest) = true then
      whole server before (c :: rest) || past server (before ++ [c]) (server.length - 1) rest
    else past server (before ++ [c]) (skip - 1) rest

/-- It missed `a_a` in `xa_a_a_`: its first occurrence is part of `xa_a`, and
the whole segment starts inside that one. -/
theorem overlap_was_missed :
    past "a_a".toList [] 0 "xa_a_a_".toList = false ∧
      names "a_a".toList "read".toList "xa_a_a_read".toList = true := by decide

/-- One name may be two servers': with `my-fs` and `fs`, `mcp__my-fs__read`
holds each as a whole segment. -/
theorem two_servers :
    names "my-fs".toList "read".toList "mcp__my-fs__read".toList = true ∧
      names "fs".toList "read".toList "mcp__my-fs__read".toList = true := by decide

end Drsg.Tools
