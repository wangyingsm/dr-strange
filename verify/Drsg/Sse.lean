/-!
A stream of server-sent events: `lines` and `events` in
`crates/dr-strange-replay/src/sse.rs`, which turn a streamed answer into the
events it is assembled from before it is recorded.

A line ends in CRLF, LF or a bare CR, and one stream may mix them. An empty
line closes an event; its `data:` lines are joined with a newline, its last
`event:` line names it, every other line is passed over, and an event without
data is dropped. The end of the stream closes the last event, where a browser
would discard it: an answer cut short is refused later, by its own format.

The claims: `lines` gives back exactly the lines a stream was written with
(`lines_written`), and every stream is written that way (`every_stream`); so
the endings chosen never change the events (`endings_do_not_matter`), and the
events are exactly the blocks written (`events_written`). Before the fix a bare
CR ended nothing, and two events were read as one (`bare_cr_ran_together`).
-/

namespace Drsg.Sse

/-- A line of the stream. -/
abbrev Line := List Char

/-- How a line ends. -/
inductive Ending where
  | crlf
  | lf
  | cr
deriving DecidableEq

/-- An ending's characters. -/
def Ending.text : Ending → List Char
  | .crlf => ['\r', '\n']
  | .lf => ['\n']
  | .cr => ['\r']

/-- An event: its name, if any, and its data. -/
structure Event where
  name : Option Line
  data : List Char
deriving DecidableEq

/-! ## The code -/

/-- Whether a character is part of a line. -/
def inLine (c : Char) : Bool := c != '\r' && c != '\n'

/-- What follows the line ending a text starts with. -/
def afterEnding : List Char → List Char
  | '\r' :: '\n' :: r => r
  | _ :: r => r
  | [] => []

/-- Dropping an ending never lengthens the text. -/
theorem afterEnding_le (s : List Char) : (afterEnding s).length ≤ s.length - 1 := by
  unfold afterEnding; split <;> simp

/-- `lines`: up to the first CR or LF, then on past that ending. -/
def lines (s : List Char) : List Line :=
  if _h : s = [] then []
  else s.takeWhile inLine :: lines (afterEnding (s.dropWhile inLine))
termination_by s.length
decreasing_by
  have := afterEnding_le (s.dropWhile inLine)
  have := (List.dropWhile_sublist inLine (l := s)).length_le
  have := List.length_pos_iff.mpr _h
  omega

/-- `strip_prefix`. -/
def strip (p l : Line) : Option Line := if p.isPrefixOf l then some (l.drop p.length) else none

/-- One leading space off. -/
def unspace : Line → Line
  | ' ' :: r => r
  | l => l

/-- `char::is_whitespace`: Unicode's `White_Space`. -/
def isSpace (c : Char) : Bool :=
  let n := c.toNat
  (9 ≤ n && n ≤ 13) || n == 32 || n == 0x85 || n == 0xA0 || n == 0x1680 ||
    (0x2000 ≤ n && n ≤ 0x200A) || n == 0x2028 || n == 0x2029 || n == 0x202F || n == 0x205F ||
    n == 0x3000

/-- `str::trim`. -/
def trim (l : Line) : Line := ((l.dropWhile isSpace).reverse.dropWhile isSpace).reverse

/-- `data:`. -/
def dataHdr : Line := ['d', 'a', 't', 'a', ':']
/-- `event:`. -/
def eventHdr : Line := ['e', 'v', 'e', 'n', 't', ':']

/-- Lines joined with a newline. -/
def join (ls : List Line) : List Char := ['\n'].intercalate ls

/-- The reader's state: the events so far, and the open event's name and data. -/
structure St where
  out : List Event
  name : Option Line
  data : List Line

/-- One line. -/
def step (st : St) (line : Line) : St :=
  if line = [] then
    ⟨if st.data = [] then st.out else st.out ++ [⟨st.name, join st.data⟩], none, []⟩
  else match strip dataHdr line with
    | some v => { st with data := st.data ++ [unspace v] }
    | none => match strip eventHdr line with
      | some v => { st with name := some (trim v) }
      | none => st

/-- The events of a stream's lines, an empty one closing the last. -/
def read (ls : List Line) : List Event := ((ls ++ [[]]).foldl step ⟨[], none, []⟩).out

/-- `events`. -/
def events (s : List Char) : List Event := read (lines s)

/-! ## The lines -/

/-- A stream as written: each line with its ending, and a last line without one. -/
def write (segs : List (Line × Ending)) (last : Line) : List Char :=
  segs.flatMap (fun p => p.1 ++ p.2.text) ++ last

/-- The lines written: the last counts unless it is empty. -/
def written (segs : List (Line × Ending)) (last : Line) : List Line :=
  segs.map (·.1) ++ if last = [] then [] else [last]

/-- A line holding no ending. -/
def Plain (l : Line) : Prop := ∀ c ∈ l, inLine c = true

/-- That a text can be read back: no line holds an ending, and no bare CR is
followed by an LF, which would be one CRLF. -/
def Ok : List (Line × Ending) → Line → Prop
  | [], last => Plain last
  | (l, e) :: segs, last =>
    Plain l ∧ (e = .cr → (write segs last).head? ≠ some '\n') ∧ Ok segs last

/-- The whole of a plain line is taken. -/
theorem take_plain {l : Line} (h : Plain l) (r : List Char)
    (hr : ∀ c, r.head? = some c → inLine c = false) :
    (l ++ r).takeWhile inLine = l ∧ (l ++ r).dropWhile inLine = r := by
  induction l with
  | nil =>
    cases r with
    | nil => simp
    | cons c r => simp [hr c rfl]
  | cons c l ih =>
    have hc := h c (List.mem_cons_self ..)
    have := ih fun d hd => h d (List.mem_cons_of_mem _ hd)
    simp [hc, this]

/-- A line and its ending come off the front together. -/
theorem lines_cons {l : Line} (h : Plain l) (e : Ending) (r : List Char)
    (hr : e = .cr → r.head? ≠ some '\n') : lines (l ++ e.text ++ r) = l :: lines r := by
  have hne : l ++ e.text ++ r ≠ [] := by cases e <;> simp [Ending.text]
  have hh : ∀ c, (e.text ++ r).head? = some c → inLine c = false := by
    cases e <;> simp [Ending.text, inLine]
  have ht := take_plain h (e.text ++ r) hh
  have ha : afterEnding (e.text ++ r) = r := by
    cases e with
    | crlf => rfl
    | lf => simp [Ending.text, afterEnding]
    | cr =>
      cases r with
      | nil => rfl
      | cons c r =>
        have : c ≠ '\n' := by simpa using hr rfl
        simp [Ending.text, afterEnding, this]
  rw [lines, dite_eq_right hne, List.append_assoc, ht.1, ht.2, ha]

/-- `lines` gives back exactly the lines written, whichever ending each has. -/
theorem lines_written (segs : List (Line × Ending)) (last : Line) (h : Ok segs last) :
    lines (write segs last) = written segs last := by
  induction segs with
  | nil =>
    simp only [write, written, List.flatMap_nil, List.map_nil, List.nil_append]
    by_cases hl : last = []
    · subst hl; simp [lines]
    · have := take_plain h [] (by simp)
      rw [List.append_nil] at this
      rw [lines, dite_eq_right hl, this.1, this.2]
      simp [hl, afterEnding, lines]
  | cons p segs ih =>
    obtain ⟨l, e⟩ := p
    obtain ⟨hl, hcr, hs⟩ := h
    have : write ((l, e) :: segs) last = l ++ e.text ++ write segs last := by simp [write]
    rw [this, lines_cons hl e _ hcr, ih hs]
    simp [written]

/-- Every text is some lines written so: nothing is outside `lines_written`. -/
theorem every_stream (s : List Char) : ∃ segs last, Ok segs last ∧ write segs last = s := by
  induction s with
  | nil => exact ⟨[], [], by simp [Ok, Plain], rfl⟩
  | cons c s ih =>
    obtain ⟨segs, last, hok, rfl⟩ := ih
    have nil : Plain [] := by simp [Plain]
    by_cases hlf : c = '\n'
    · exact ⟨([], .lf) :: segs, last, ⟨nil, by simp, hok⟩, by simp [write, Ending.text, hlf]⟩
    by_cases hcr : c = '\r'
    · subst hcr
      by_cases hn : (write segs last).head? = some '\n'
      · -- The LF that follows is the first line's own: the two are one CRLF.
        cases segs with
        | nil =>
          cases last with
          | nil => simp [write] at hn
          | cons d t =>
            have : d = '\n' := by simpa [write] using hn
            have := hok d (List.mem_cons_self ..)
            simp_all [inLine]
        | cons p segs =>
          obtain ⟨l, e⟩ := p
          obtain ⟨hl, _, hs⟩ := hok
          cases l with
          | cons d t =>
            have : d = '\n' := by simpa [write] using hn
            have := hl d (List.mem_cons_self ..)
            simp_all [inLine]
          | nil =>
            cases e with
            | lf => exact ⟨([], .crlf) :: segs, last, ⟨nil, by simp, hs⟩, by simp [write, Ending.text]⟩
            | crlf => simp [write, Ending.text] at hn
            | cr => simp [write, Ending.text] at hn
      · exact ⟨([], .cr) :: segs, last, ⟨nil, fun _ => hn, hok⟩, by simp [write, Ending.text]⟩
    · have hc : inLine c = true := by simp [inLine, hlf, hcr]
      have ext : ∀ {l : Line}, Plain l → Plain (c :: l) := by
        intro l h d hd
        rcases List.mem_cons.mp hd with rfl | hd
        · exact hc
        · exact h d hd
      cases segs with
      | nil => exact ⟨[], c :: last, ext hok, by simp [write]⟩
      | cons p segs =>
        obtain ⟨l, e⟩ := p
        exact ⟨(c :: l, e) :: segs, last, ⟨ext hok.1, hok.2⟩, by simp [write]⟩

/-- The endings chosen never change the events. -/
theorem endings_do_not_matter (a b : List (Line × Ending)) (last : Line) (ha : Ok a last)
    (hb : Ok b last) (h : a.map (·.1) = b.map (·.1)) :
    events (write a last) = events (write b last) := by
  simp only [events, lines_written _ _ ha, lines_written _ _ hb, written, h]

/-! ## The events -/

/-- A line of an event. -/
inductive Field where
  /-- Data, after `data:` and, if the flag is set, a space. -/
  | data (space : Bool) (t : Line)
  /-- A name, after `event:`. -/
  | name (t : Line)
  /-- A comment, an `id:`, a `retry:`, or anything else. -/
  | other (l : Line)

/-- A field as the stream writes it. -/
def Field.text : Field → Line
  | .data true t => dataHdr ++ ' ' :: t
  | .data false t => dataHdr ++ t
  | .name t => eventHdr ++ t
  | .other l => l

/-- That a field is what it says: data starting with a space is written after
one, and another line is neither empty nor a `data:` or `event:`. -/
def Field.Ok : Field → Prop
  | .data space t => space = true ∨ t.head? ≠ some ' '
  | .name _ => True
  | .other l => l ≠ [] ∧ dataHdr.isPrefixOf l = false ∧ eventHdr.isPrefixOf l = false

/-- A field's data. -/
def Field.data? : Field → Option Line
  | .data _ t => some t
  | _ => none

/-- The name a field gives. -/
def Field.name? : Field → Option Line
  | .name t => some (trim t)
  | _ => none

/-- The event a block is: its data joined, under its last name; none without data. -/
def event (b : List Field) : Option Event :=
  let data := b.filterMap Field.data?
  if data = [] then none else some ⟨(b.filterMap Field.name?).getLast?, join data⟩

/-- The lines of some blocks, each closed by an empty line but the last. -/
def blockLines (bs : List (List Field)) (last : List Field) : List Line :=
  bs.flatMap (fun b => b.map Field.text ++ [[]]) ++ last.map Field.text

/-- A field adds its data or its name to the open event. -/
theorem step_field (st : St) (f : Field) (h : f.Ok) :
    step st f.text = ⟨st.out, f.name?.or st.name, st.data ++ f.data?.toList⟩ := by
  cases f with
  | data space t =>
    cases space with
    | true => simp [step, Field.text, dataHdr, strip, List.isPrefixOf, unspace, Field.name?, Field.data?]
    | false =>
      have : unspace t = t := by
        cases t with
        | nil => rfl
        | cons c t =>
          have : c ≠ ' ' := by simpa [Field.Ok] using h
          simp [unspace, this]
      simp [step, Field.text, dataHdr, strip, List.isPrefixOf, this, Field.name?, Field.data?]
  | name t =>
    simp [step, Field.text, dataHdr, eventHdr, strip, List.isPrefixOf, Field.name?, Field.data?]
  | other l =>
    obtain ⟨h0, h1, h2⟩ := h
    simp [step, Field.text, strip, h0, h1, h2, Field.name?, Field.data?]

/-- A block's lines gather its data and its last name. -/
theorem fields_run (b : List Field) (h : ∀ f ∈ b, f.Ok) : ∀ st : St,
    (b.map Field.text).foldl step st =
      ⟨st.out, (b.filterMap Field.name?).getLast?.or st.name, st.data ++ b.filterMap Field.data?⟩ := by
  induction b with
  | nil => intro st; simp
  | cons f b ih =>
    intro st
    rw [List.map_cons, List.foldl_cons, step_field st f (h f (List.mem_cons_self ..)),
      ih fun g hg => h g (List.mem_cons_of_mem _ hg)]
    cases f <;> simp [Field.name?, Field.data?, List.filterMap_cons, List.getLast?_cons]

/-- A closed block is its event, and leaves nothing open. -/
theorem block_run (b : List Field) (h : ∀ f ∈ b, f.Ok) (out : List Event) :
    (b.map Field.text ++ [[]]).foldl step ⟨out, none, []⟩ = ⟨out ++ (event b).toList, none, []⟩ := by
  rw [List.foldl_append, fields_run b h]
  by_cases hd : b.filterMap Field.data? = [] <;> simp [step, event, hd]

/-- Read back, some blocks' lines are exactly their events, in order. -/
theorem read_blocks (bs : List (List Field)) (last : List Field)
    (h : ∀ b ∈ bs, ∀ f ∈ b, f.Ok) (hl : ∀ f ∈ last, f.Ok) :
    read (blockLines bs last) = (bs ++ [last]).filterMap event := by
  have key : ∀ (bs : List (List Field)), (∀ b ∈ bs, ∀ f ∈ b, f.Ok) → ∀ out,
      (bs.flatMap (fun b => b.map Field.text ++ [[]])).foldl step ⟨out, none, []⟩ =
        ⟨out ++ bs.filterMap event, none, []⟩ := by
    intro bs
    induction bs with
    | nil => intro _ out; simp
    | cons b bs ih =>
      intro h out
      rw [List.flatMap_cons, List.foldl_append, block_run b (h b (List.mem_cons_self ..)),
        ih fun c hc => h c (List.mem_cons_of_mem _ hc)]
      cases he : event b <;> simp [he]
  unfold read blockLines
  rw [List.append_assoc, List.foldl_append, key bs h, block_run last hl, List.filterMap_append]
  cases he : event last <;> simp [he]

/-- A stream's events are exactly the blocks it was written with, in order,
whichever ending each line has and whether or not the last block was closed. -/
theorem events_written (bs : List (List Field)) (last : List Field)
    (h : ∀ b ∈ bs, ∀ f ∈ b, f.Ok) (hl : ∀ f ∈ last, f.Ok)
    (segs : List (Line × Ending)) (tail : Line) (hok : Ok segs tail)
    (hw : written segs tail = blockLines bs last) :
    events (write segs tail) = (bs ++ [last]).filterMap event := by
  rw [events, lines_written segs tail hok, hw, read_blocks bs last h hl]

/-! ## Before the fix -/

/-- One trailing CR off. -/
def chomp (l : Line) : Line := if l.getLast? = some '\r' then l.dropLast else l

/-- `str::lines`, then a trailing CR stripped: only an LF ended a line. -/
def oldLines (cur : Line) : List Char → List Line
  | [] => if cur = [] then [] else [chomp cur]
  | '\n' :: r => chomp (chomp cur) :: oldLines [] r
  | c :: r => oldLines (cur ++ [c]) r

/-- Two events ended by bare CRs were read as one, its data running on over
the other's `data:`. -/
theorem bare_cr_ran_together :
    let s := ("data: 1\r\rdata: 2\r\r").toList
    events s = [⟨none, ['1']⟩, ⟨none, ['2']⟩] ∧
      read (oldLines [] s) = [⟨none, "1\r\rdata: 2\r".toList⟩] := by
  refine ⟨?_, by decide⟩
  exact events_written [[.data true ['1']], [.data true ['2']]] []
    (by simp [Field.Ok]) (by simp)
    [("data: 1".toList, .cr), ([], .cr), ("data: 2".toList, .cr), ([], .cr)] []
    (by simp [Ok, Plain, inLine, write, Ending.text]) (by decide)

end Drsg.Sse
