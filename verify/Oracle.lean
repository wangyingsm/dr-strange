import Drsg

/-!
The differential oracle: runs the proved models on requests read from stdin, one
per line, and answers each on one line of stdout. The differential tests send
the same requests to the Rust code each model describes and compare:
`crates/dr-strange-core/tests/lean_keys.rs` for `storage::keys`, and a test
beside the code for each of the others.

Numbers are decimal; byte strings are lowercase hex, `-` for the empty string.
An encoder answers with the key; a parser answers with its fields, or `err`
(Rust `Err`) or `none` (Rust `None`).
-/

open Drsg Drsg.Keys
open Drsg.Follow (Msg)

/-- `ok` or `err`. -/
def verdict (b : Bool) : String := if b then "ok" else "err"

/-- The value of one hex digit. -/
def hexDigit (c : Char) : Option Nat :=
  if '0' ≤ c ∧ c ≤ '9' then some (c.toNat - '0'.toNat)
  else if 'a' ≤ c ∧ c ≤ 'f' then some (c.toNat - 'a'.toNat + 10)
  else none

/-- A byte string from hex. -/
def unhex (s : String) : Option (List Nat) :=
  if s == "-" then some [] else go s.toList
where
  go : List Char → Option (List Nat)
    | [] => some []
    | a :: b :: rest => do
      let hi ← hexDigit a
      let lo ← hexDigit b
      let tl ← go rest
      pure ((hi * 16 + lo) :: tl)
    | [_] => none

/-- A byte string as hex. -/
def hex (bs : List Nat) : String :=
  if bs.isEmpty then "-" else String.join (bs.map fun b =>
    let d := fun n => if n < 10 then Char.ofNat (48 + n) else Char.ofNat (87 + n)
    String.singleton (d (b / 16)) ++ String.singleton (d (b % 16)))

/-- What `String::from_utf8` accepts. -/
def validUtf8 (bs : List Nat) : Bool :=
  (String.fromUTF8? (ByteArray.mk (bs.map (·.toUInt8)).toArray)).isSome

/-- A field list on one line. -/
def fields (ns : List Nat) : String := " ".intercalate (ns.map toString)

/-- The whitespace-separated words of a line. -/
def words (cs : List Char) : List String :=
  let rec go : List Char → List Char → List String
    | [], acc => if acc.isEmpty then [] else [String.ofList acc.reverse]
    | c :: rest, acc =>
      if c.isWhitespace then
        if acc.isEmpty then go rest [] else String.ofList acc.reverse :: go rest []
      else go rest (c :: acc)
  go cs []

/-- A committed version, `key:seq:value`, `-` for a tombstone. -/
def version (w : String) : Option Lsm.V :=
  match w.splitOn ":" with
  | [k, q, "-"] => some ⟨k.toNat!, q.toNat!, none⟩
  | [k, q, v] => some ⟨k.toNat!, q.toNat!, some v.toNat!⟩
  | _ => none

/-- The WAL steps of a scenario: `cTFR` commits the next commit with the torn,
fsync and rollback seams armed where the digit is `1`, `o` reopens. Each answers
`ok` or `err` for a commit, and `r` and the commits the store holds for a
reopen. -/
def walRun : Wal.W → Nat → List String → List String
  | _, _, [] => []
  | w, n, "o" :: rest =>
    let w := Wal.reopen w
    ("r" ++ ",".intercalate (w.acked.map toString)) :: walRun w n rest
  | w, n, s :: rest =>
    let b := fun (i : Nat) => s.toList.getD i '0' == '1'
    let (w, ok) := Wal.commit w n (b 1) (b 2) (b 3)
    verdict ok :: walRun w (n + 1) rest

/-- A message of a follow scenario: `b<seq>` a batch, `m` a message that does
not decode, `c` a close, `e` an error, `p` a ping. -/
def msg (w : String) : Msg :=
  match w.toList with
  | 'b' :: n => .bin (some (String.ofList n).toNat!)
  | 'm' :: _ => .bin none
  | 'c' :: _ => .close
  | 'e' :: _ => .err
  | _ => .ping

/-- An edge of a sync request, `src:ty:dst:content`. -/
def edge (w : String) : Option Sync.E :=
  match w.splitOn ":" with
  | [a, t, b, c] => some ⟨a.toNat!, t.toNat!, b.toNat!, c.toNat!⟩
  | _ => none

/-- A comma-separated list, `-` for none. -/
def items (w : String) : List String := if w == "-" then [] else w.splitOn ","

/-- An edge key as a sync answer writes it, `src:ty:dst`. -/
def keyText (k : Sync.Key) : String := s!"{k.1}:{k.2.1}:{k.2.2}"

/-- A value of a `truth` request: `n` null, `t` or `f`, `i<int>`, `s<text>`. -/
def tvalue (w : String) : Truth.V :=
  match w.toList with
  | ['n'] => .null
  | ['t'] => .bool true
  | ['f'] => .bool false
  | 'i' :: n => .int (String.ofList n).toInt!
  | 's' :: s => .str (String.ofList s)
  | _ => .null

/-- A predicate in prefix form: a value, `p<k>` a property, an operator and its
operands, `in<n>` a needle and `n` items. -/
partial def tparse : List String → Option (Truth.E × List String)
  | [] => none
  | w :: rest =>
    let two := fun (f : Truth.E → Truth.E → Truth.E) => do
      let (a, rest) ← tparse rest
      let (b, rest) ← tparse rest
      pure (f a b, rest)
    let cmp := fun op => two (Truth.E.cmp op)
    match w with
    | "=" => cmp .eq
    | "<>" => cmp .ne
    | "<" => cmp .lt
    | "<=" => cmp .le
    | ">" => cmp .gt
    | ">=" => cmp .ge
    | "and" => two .and
    | "or" => two .or
    | "not" => do let (a, rest) ← tparse rest; pure (.not a, rest)
    | "null" => do let (a, rest) ← tparse rest; pure (.isNull a, rest)
    | _ => match w.toList with
      | 'p' :: k => some (.prop (String.ofList k).toNat!, rest)
      | 'i' :: 'n' :: n => do
        let (x, rest) ← tparse rest
        let rec items : Nat → List String → Option (Truth.E × List String)
          | 0, rest => some (.lit (.bool false), rest)
          | n + 1, rest => do
            let (i, rest) ← tparse rest
            let (tl, rest) ← items n rest
            pure (.or (.cmp .eq x i) tl, rest)
        items (String.ofList n).toNat! rest
      | _ => some (.lit (tvalue w), rest)

/-- The files of a `hunks` request: `f:<path>` or `d` (deleted) opens a file,
`h:<start>:<len>` adds a hunk with that new side. -/
partial def hfiles : List String → List Hunks.File
  | [] => []
  | w :: ws =>
    let (hs, rest) := (ws.span (·.startsWith "h:"))
    let hunk := fun (h : String) => match h.splitOn ":" with
      | [_, s, l] => some (⟨0, 0, s.toNat!, l.toNat!, []⟩ : Hunks.Hunk)
      | _ => none
    let path := if w.startsWith "f:" then some (w.toList.drop 2) else none
    ⟨[], path, hs.filterMap hunk⟩ :: hfiles rest

/-- Ranges grouped by consecutive file, `path:start-end,…`. -/
partial def hgroups : List (Hunks.Line × Nat × Nat) → List String
  | [] => []
  | (p, s, e) :: rest =>
    let (same, other) := rest.span (·.1 == p)
    let rs := ((p, s, e) :: same).map fun r => s!"{r.2.1}-{r.2.2}"
    s!"{String.ofList p}:{",".intercalate rs}" :: hgroups other

/-- A property value in prefix form and the words after it: `n`, `t`, `f`,
`i<int>`, `d<f64 bits>`, `s<hex>` text, `b<hex>` bytes, `v<n>` and `n` floats,
`l<n>` and `n` values, `m<n>` and `n` entries, each a hex key, a value, and `-`
or `+<hex>` for its description. -/
partial def propVal : List String → Option (Order.Val × List String)
  | [] => none
  | w :: rest =>
    let arg := String.ofList (w.toList.drop 1)
    let byteText := fun (w : String) => (unhex w).getD []
    let rec list : Nat → List String → Option (Order.Vals × List String)
      | 0, rest => some (.nil, rest)
      | n + 1, rest => do
        let (v, rest) ← propVal rest
        let (vs, rest) ← list n rest
        pure (.cons v vs, rest)
    let rec entries : Nat → List String → Option (Order.Entries × List String)
      | n + 1, k :: rest => do
        let (v, rest) ← propVal rest
        let d :: rest := rest | none
        let (es, rest) ← entries n rest
        let d := if d == "-" then none else some (byteText (String.ofList (d.toList.drop 1)))
        pure (.cons (byteText k) v d es, rest)
      | _, rest => some (.nil, rest)
    match w.toList.head? with
    | some 'n' => some (.null, rest)
    | some 't' => some (.bool true, rest)
    | some 'f' => some (.bool false, rest)
    | some 'i' => some (.int arg.toInt!, rest)
    | some 'd' => some (.float (Compare.decode arg.toNat!), rest)
    | some 's' => some (.str (byteText arg), rest)
    | some 'b' => some (.bytes (byteText arg), rest)
    | some 'v' =>
      let n := arg.toNat!
      some (.vector ((rest.take n).map fun b => Compare.decode b.toNat!), rest.drop n)
    | some 'l' => (list arg.toNat! rest).map fun (vs, rest) => (.list vs, rest)
    | some 'm' => (entries arg.toNat! rest).map fun (es, rest) => (.map es, rest)
    | _ => none

/-- Every value of a line. -/
partial def propVals (ws : List String) : List Order.Val :=
  match propVal ws with
  | none => []
  | some (v, ws) => v :: propVals ws

/-- A float as its parts: sign and kind, or `m` and `e`. -/
def floatText : Compare.F → String
  | .nan s => if s then "-nan" else "+nan"
  | .inf s => if s then "-inf" else "+inf"
  | .zero s => if s then "-0" else "+0"
  | .fin m e => s!"{m}e{e}"

mutual
/-- A value as `propVal` reads it, a float written by its parts. -/
partial def valText : Order.Val → String
  | .null => "n"
  | .bool b => if b then "t" else "f"
  | .int i => s!"i{i}"
  | .float f => s!"d{floatText f}"
  | .str s => s!"s{hex s}"
  | .bytes s => s!"b{hex s}"
  | .vector fs => " ".intercalate (s!"v{fs.length}" :: fs.map floatText)
  | .list vs => let ws := valsText vs; " ".intercalate (s!"l{ws.length}" :: ws)
  | .map es => let ws := entriesText es; " ".intercalate (s!"m{ws.length}" :: ws)
/-- Each item of a list. -/
partial def valsText : Order.Vals → List String
  | .nil => []
  | .cons v vs => valText v :: valsText vs
/-- Each entry of a map. -/
partial def entriesText : Order.Entries → List String
  | .nil => []
  | .cons k v d es =>
    s!"{hex k} {valText v} {(d.map fun d => "+" ++ hex d).getD "-"}" :: entriesText es
end

/-- A returned column: `k` a key, or `c`ount, m`i`n, m`a`x, co`l`lect, then `d`
where distinct and `*` where it has no argument. -/
def tailItem (w : String) : Option Tail.Item :=
  let flags := w.toList.drop 1
  let agg := fun f => some (.agg f (flags.contains 'd') (flags.contains '*'))
  match w.toList.head? with
  | some 'k' => some .key
  | some 'c' => agg .count
  | some 'i' => agg .min
  | some 'a' => agg .max
  | some 'l' => agg .collect
  | _ => none

/-- Values in rows of `n`. -/
partial def tailRows (n : Nat) (vs : List Order.Val) : List Tail.Row :=
  if vs.isEmpty || n == 0 then [] else vs.take n :: tailRows n (vs.drop n)

/-- An ordering as the test writes it. -/
def ordWord : Ordering → String
  | .lt => "lt"
  | .eq => "eq"
  | .gt => "gt"

/-- A mutation of a `history` request: `n:<labels>`, `e:<src>:<dst>:<type>`,
`l:<node>:<labels>`, `t:<edge>:<type>`, `d:<node>`, `x:<edge>`. -/
def mutation (w : String) : Option Counters.Op :=
  let labels := fun (s : String) => (items s).map (·.toNat!)
  match w.splitOn ":" with
  | ["n", ls] => some (.node (labels ls))
  | ["e", a, b, t] => some (.edge a.toNat! b.toNat! t.toNat!)
  | ["l", n, ls] => some (.relabel n.toNat! (labels ls))
  | ["t", e, t] => some (.retype e.toNat! t.toNat!)
  | ["d", n] => some (.dropNode n.toNat!)
  | ["x", e] => some (.dropEdge e.toNat!)
  | _ => none

/-- A row as the test writes it, its names all below 8. -/
def rowText (r : Counters.Row) : String :=
  let counts := fun (f : Nat → Nat) => match (List.range 8).filter (f · ≠ 0) with
    | [] => "-"
    | ks => ",".intercalate (ks.map fun k => s!"{k}={f k}")
  s!"{r.nodes}/{r.edges}/{counts r.labels}/{counts r.types}"

/-- The row after each transaction of a `history` request, `c` committing the
mutations before it and `r` dropping them. -/
def counterRun : Counters.Store × Counters.Row → List Counters.Op → List String → List String
  | _, _, [] => []
  | x, ops, w :: ws =>
    if w == "c" || w == "r" then
      let x := Counters.run x ⟨ops.reverse, w == "c"⟩
      rowText x.2 :: counterRun x [] ws
    else counterRun x ((mutation w).toList ++ ops) ws

/-- A text as hex of its UTF-8. -/
def hexText (cs : List Char) : String := hex ((String.ofList cs).toUTF8.toList.map (·.toNat))

/-- The events of a stream given as UTF-8, `-` for none: each its name, `n` before
it and `-` for none, and its data. -/
def sseText (bs : List Nat) : String :=
  match String.fromUTF8? (ByteArray.mk (bs.map (·.toUInt8)).toArray) with
  | none => "err"
  | some s => match Sse.events s.toList with
    | [] => "-"
    | es => " ".intercalate (es.map fun e =>
      s!"{(e.name.map fun n => "n" ++ hexText n).getD "-"}:{hexText e.data}")

/-- The answer to each `q` of a `runs` request: the run held, and the others served. -/
def runsText : Binding.St → List String → List String
  | _, [] => []
  | s, w :: ws =>
    let nums := fun (w : String) => (items w).map (·.toNat!)
    match w.splitOn ":" with
    | ["b", run, ids] => runsText (Binding.step s (.bind (nums ids) run.toNat!)) ws
    | ["q", ids] =>
      let others := (Binding.avoid s (nums ids)).mergeSort
      let own := ((Binding.held s (nums ids)).map toString).getD "-"
      s!"{own}/{if others.isEmpty then "-" else ",".intercalate (others.map toString)}" :: runsText s ws
    | _ => runsText (Binding.step s .unbind) ws

/-- A block of a `key` request: its letter, then its fields as hex. -/
def canonBlock (w : String) : Option Canon.Block :=
  let bytes := fun (w : String) => (unhex w).getD []
  let rec pairs : List String → List (List Nat × List Nat)
    | k :: v :: rest => (bytes k, bytes v) :: pairs rest
    | _ => []
  match w.splitOn ":" with
  | ["t", t] => some (.text (bytes t))
  | ["u", c, n, i] => some (.use (bytes c) (bytes n) (bytes i))
  | "r" :: c :: e :: t :: ms => some (.result (bytes c) (e == "1") (bytes t) (pairs ms))
  | ["p", k, v] => some (.part (bytes k) (bytes v))
  | _ => none

/-- The role a `key` request names. -/
def canonRole : String → Canon.Role
  | "system" => .system | "user" => .user | "assistant" => .assistant | _ => .tool

/-- The text a hex word spells in UTF-8. -/
def charsOf (w : String) : List Char :=
  ((String.fromUTF8? (ByteArray.mk (((unhex w).getD []).map (·.toUInt8)).toArray)).getD "").toList

mutual

/-- A value of a `json` request, and the words after it: `z`, `y` and `n` for
null, true and false, `#` a number, `s` a string, `[` items `]`, and `{` pairs
`}`, each a key and a value. -/
partial def jsonValue : List String → Json.Value × List String
  | "z" :: ws => (.null, ws)
  | "y" :: ws => (.bool true, ws)
  | "n" :: ws => (.bool false, ws)
  | "#" :: t :: ws => (.num (charsOf t), ws)
  | "s" :: t :: ws => (.str (charsOf t), ws)
  | "[" :: ws => let (xs, ws) := jsonItems ws; (.arr xs, ws)
  | "{" :: ws => let (ps, ws) := jsonPairs ws; (.obj ps, ws)
  | ws => (.null, ws.drop 1)

/-- The items up to the `]`. -/
partial def jsonItems : List String → List Json.Value × List String
  | [] => ([], [])
  | "]" :: ws => ([], ws)
  | ws => let (x, ws) := jsonValue ws; let (xs, ws) := jsonItems ws; (x :: xs, ws)

/-- The pairs up to the `}`. -/
partial def jsonPairs : List String → List (List Char × Json.Value) × List String
  | [] => ([], [])
  | "}" :: ws => ([], ws)
  | k :: ws =>
    let (x, ws) := jsonValue ws; let (ps, ws) := jsonPairs ws; ((charsOf k, x) :: ps, ws)

end

/-- A flag. -/
def flag (w : String) : Bool := w == "1"

/-- A token, or `none` for one not set or not presented. -/
def tokenWord (w : String) : Option (List Nat) := if w == "none" then none else some ((unhex w).getD [])

/-- An origin by its class. -/
def origin : String → Gate.Origin
  | "absent" => .absent
  | "loopback" => .loopback
  | "network" => .network
  | _ => .foreign

/-- What a method needs, by name. -/
def access : String → Gate.Access
  | "read" => .read
  | "write" => .write
  | _ => .admin

/-- An address: its version and its bits as a number. -/
def addrWord (w : String) : Gate.Addr :=
  match w.splitOn ":" with
  | ["4", n] => .v4 n.toNat!
  | [_, n] => .v6 n.toNat!
  | _ => .v4 0

/-- An address as `addrWord` reads it. -/
def addrText : Gate.Addr → String
  | .v4 n => s!"4:{n}"
  | .v6 n => s!"6:{n}"

/-- The addresses the test forwards, as Rust parses them. -/
def client (s : List Char) : Option Gate.Addr :=
  [("10.0.0.1", .v4 0x0a000001), ("203.0.113.9", .v4 0xcb007109), ("127.0.0.1", .v4 0x7f000001),
    ("2001:db8::7", .v6 0x20010db8000000000000000000000007),
    ("2001:db8::1:0:0:7", .v6 0x20010db8000000000001000000000007),
    ("::ffff:203.0.113.9", .v6 0xffffcb007109)].lookup (String.ofList s)

/-- A presented token: address, milliseconds, whether it is the right one. -/
def guess (w : String) : Option Gate.Try :=
  match w.splitOn ":" with
  | [p, t, r] => some ⟨p.toNat!, t.toNat!, flag r⟩
  | _ => none

/-- What a presented token met. -/
def met : Gate.Verdict → String
  | .locked w => s!"l{w}"
  | .passed => "p"
  | .wrong => "w"
  | .throttled w => s!"t{w}"

/-- A graph, each node as `id:target,target`, `-` for none. Targets that are not
among the nodes are left out, as `Frame::build` leaves them. -/
def graph (ws : List String) : List Nat × (Nat → List Nat) :=
  let at_ := ws.filterMap fun w => match w.splitOn ":" with
    | [v, to] => some (v.toNat!, (items to).map (·.toNat!))
    | _ => none
  let nodes := at_.map (·.1)
  (nodes, fun v => ((at_.lookup v).getD []).filter (nodes.contains ·))

/-- An edge of a `path` request, `target/id/weight`. A whole weight is itself,
`inf` bars the edge, and any other counts as 1, as `edge_weight` has it. -/
def arc (w : String) : Option (Shortest.Arc (Option Nat)) :=
  match w.splitOn "/" with
  | [u, e, "inf"] => some (u.toNat!, e.toNat!, none)
  | [u, e, w] => some (u.toNat!, e.toNat!, some (w.toNat?.getD 1))
  | _ => none

/-- A weighted graph, each node as `id:edge,edge`, `-` for none. -/
def arcs (ws : List String) : List Nat × (Nat → List (Shortest.Arc (Option Nat))) :=
  let at_ := ws.filterMap fun w => match w.splitOn ":" with
    | [v, to] => some (v.toNat!, (items to).filterMap arc)
    | _ => none
  let nodes := at_.map (·.1)
  (nodes, fun v => ((at_.lookup v).getD []).filter (nodes.contains ·.1))

/-- `runs_named`: how many runs, and the first three by name. -/
def runsNamed (runs : List Diverge.Run) : String :=
  let names := ", ".intercalate ((runs.take 3).map fun r => toString r.name)
  let more := if 3 < runs.length then s!" +{runs.length - 3}" else ""
  s!"{runs.length} run(s) [{names}{more}]"

/-- `step_name`: a position on a path, as a reader counts it. -/
def stepName : Nat → String
  | 0 => "the task"
  | 1 => "the environment"
  | n => s!"message {n - 1}"

/-- One line of `diverge`, what a branch says left as `…` unless it ends. -/
def divergeLine : Diverge.Line → String
  | .together d runs more i =>
    s!"{"".pushn ' ' (2 * d)}{runsNamed runs} together for {more} more step(s), ending at {stepName i}"
  | .fork d _ more i ways =>
    s!"{"".pushn ' ' (2 * d)}{more} step(s) shared, then {ways} branches at {stepName (i + 1)}:"
  | .branch d _ b =>
    s!"{"".pushn ' ' (2 * d)}- {runsNamed b.2}: {if b.1.isSome then "…" else "ends here"}"

/-- The answer to one request line. -/
def answer (line : String) : String :=
  let ws := words line.toList
  let num := fun (s : String) => s.toNat!
  let bytes := fun (s : String) => (unhex s).getD []
  match ws with
  | ["node", p, n] => hex (nodeKey (num p) (num n))
  | ["edge", p, e] => hex (nodeKey (num p) (num e))
  | ["plane", p] => hex (planeKey (num p))
  | ["nodeplane", n] => hex (nodePlaneKey (num n))
  | ["ext", p, s] => hex (extKey (num p) (bytes s))
  | ["labelidx", p, l, n] => hex (labelIdxKey (num p) (num l) (num n))
  | ["labelidxprefix", p, l] => hex (labelIdxPrefix (num p) (num l))
  | ["adj", p, f, t, d, e] => hex (adjKey (num p) (num f) (num t) (num d) (num e))
  | ["adjprefix", p, f] => hex (adjPrefix (num p) (num f))
  | ["adjprefixtyped", p, f, t] => hex (adjPrefixTyped (num p) (num f) (num t))
  | ["counters", p] => hex (countersKey (num p))
  | ["expiry", p] => hex (expiryKey (num p))
  | ["hist", i] => hex (historyKey (num i))
  | ["vidx", p, l, pr] => hex (declKey vidxTag (num p) (bytes l) (bytes pr))
  | ["kidx", p, l, pr] => hex (declKey kidxTag (num p) (bytes l) (bytes pr))
  | ["dl", s] => hex (dictKey dlTag (bytes s))
  | ["dlr", i] => hex (dictRevKey dlrTag (num i))
  | ["dt", s] => hex (dictKey dtTag (bytes s))
  | ["dtr", i] => hex (dictRevKey dtrTag (num i))
  | ["succ", s] => match succ (bytes s) with
    | some e => hex e
    | none => "none"
  | ["pnode", s] => match parseNodeKey (bytes s) with
    | some (p, n) => fields [p, n]
    | none => "err"
  | ["padj", s] => match parseAdjKey (bytes s) with
    | some a => fields [a.plane, a.src, a.ty, a.dst, a.edge]
    | none => "err"
  | ["plabelidx", s] => match labelIdxNode (bytes s) with
    | some n => toString n
    | none => "err"
  | ["phist", s] => match parseHistoryKey (bytes s) with
    | some i => toString i
    | none => "none"
  | ["pvidx", s] => match parseDecl validUtf8 vidxTag (bytes s) with
    | some (p, l, pr) => s!"{p} {hex l} {hex pr}"
    | none => "err"
  | ["pkidx", s] => match parseDecl validUtf8 kidxTag (bytes s) with
    | some (p, l, pr) => s!"{p} {hex l} {hex pr}"
    | none => "err"
  | ["restore", s] => verdict (Frames.restore (bytes s))
  | "read" :: k :: s :: vs => match Lsm.value (Lsm.look (vs.filterMap version) (num k) (num s)) with
    | some v => toString v
    | none => "none"
  | "follow" :: cut :: ms => match Follow.forward (num cut) (Follow.readWal (ms.map msg)) with
    | [] => "-"
    | bs => fields bs
  | ["sync", x, fs, st] =>
    let r := Sync.diff ((items x).map num) ((items fs).filterMap edge) ((items st).filterMap edge) []
    let cr := r.1.map fun e => s!"{keyText (Sync.key e)}:{e.c}"
    s!"{if cr.isEmpty then "-" else ",".intercalate cr} {if r.2.isEmpty then "-" else ",".intercalate (r.2.map keyText)}"
  | "truth" :: row :: e => match tparse e with
    | some (e, []) =>
      let vs := (row.splitOn ",").map tvalue
      match Truth.eval3 (fun k => vs.getD k .null) e with
      | some true => "t"
      | some false => "f"
      | none => "u"
    | _ => s!"unknown request: {line}"
  | ["rmatch", pat, path] => verdict (Robots.matchesPath pat.toList path.toList)
  | "rallow" :: path :: rules =>
    let rule := fun (w : String) => match w.toList with
      | '+' :: p => (true, p)
      | _ :: p => (false, p)
      | [] => (false, [])
    verdict (Robots.allows (rules.map rule) path.toList)
  | "hunks" :: ws => match hgroups (Hunks.ranges (hfiles ws)) with
    | [] => "-"
    | gs => " ".intercalate gs
  | ["civil", y, m, d] =>
    let (y, m, d) := (y.toInt!, m.toInt!, d.toInt!)
    if decide (Calendar.Valid y m d) then toString (Calendar.fromCivil y m d) else "err"
  | ["days", n] =>
    let (y, m, d) := Calendar.toCivil n.toInt!
    s!"{y} {m} {d}"
  | ["instant", ms] =>
    let ((y, m, d), h, mi, s) := Calendar.fields ms.toInt!
    s!"{y} {m} {d} {h} {mi} {s}"
  | ["ip4", a, b, c, d] =>
    (Guard.classifyV4 a.toNat! b.toNat! c.toNat! d.toNat!).getD "ok"
  | ["ip6", s0, s1, s2, s3, s4, s5, s6, s7] =>
    (Guard.classify6 ⟨s0.toNat!, s1.toNat!, s2.toNat!, s3.toNat!, s4.toNat!, s5.toNat!, s6.toNat!,
      s7.toNat!⟩).getD "ok"
  | ["arith", op, x, y] =>
    let op := match op with
      | "+" => Sum.Op.add | "-" => Sum.Op.sub | "*" => Sum.Op.mul | _ => Sum.Op.div
    match Sum.arith op x.toInt! y.toInt! with
    | some z => toString z
    | none => "null"
  | "sum" :: vs =>
    let val : String → Sum.Val := fun
      | "f" => .float | "n" => .null | "s" => .other | w => .int w.toInt!
    match Sum.sum (vs.map val) with
    | none => "float"
    | some none => "null"
    | some (some z) => toString z
  | "tcmp" :: ws => match propVal ws with
    | some (a, ws) => match propVal ws with
      | some (b, _) => s!"{ordWord (Order.cmp a b)} {((Order.filter a b).map ordWord).getD "none"} {Order.same a b}"
      | none => "err"
    | none => "err"
  | "tail" :: is :: dis :: ks :: skip :: limit :: ws =>
    let is := (items is).filterMap tailItem
    let keys := (items ks).map fun w => (⟨(String.ofList (w.toList.drop 1)).toNat!, w.startsWith "-"⟩ : Tail.Key)
    let rows := tailRows is.length (propVals ws)
    let rows := Tail.table is (dis == "d") keys skip.toNat! limit.toNat? rows
    if rows.isEmpty then "-" else "/".intercalate (rows.map fun r => " ".intercalate (r.map valText))
  | "topk" :: k :: ws =>
    let item := fun (w : String) => match w.splitOn ":" with
      | [i, d] => some (Compare.decode d.toNat!, i.toNat!)
      | _ => none
    match Nearest.topK k.toNat! (ws.filterMap item) with
    | [] => "-"
    | hits => fields (hits.map (·.2))
  | "live" :: k :: more :: ws =>
    let ranked := ws.map fun w => ((String.ofList (w.toList.drop 1)).toNat!, w.startsWith "+")
    match Nearest.live ranked (·.2) (more == "t") k.toNat! k.toNat! (Nat.le_refl _) with
    | [] => "-"
    | hits => fields (hits.map (·.1))
  | "order" :: ws =>
    let (nodes, succ) := graph ws
    match Cycles.toposort succ nodes with
    | .sorted order => ",".intercalate ("sorted" :: order.map fun p => s!"{p.1}:{p.2}")
    | .cyclic v => s!"cyclic {v}"
  | "cycles" :: limit :: ws =>
    let (nodes, succ) := graph ws
    match Cycles.cycles succ limit.toNat! nodes with
    | [] => "-"
    | cs => " ".intercalate (cs.map fun c => ",".intercalate (c.map toString))
  | "components" :: ws =>
    let (nodes, succ) := graph ws
    let (rows, count) := Components.components nodes
      (nodes.flatMap fun v => (succ v).map fun u => (v, u))
    " ".intercalate (toString count :: rows.map fun r => s!"{r.1}:{r.2}")
  | "diverge" :: ws =>
    let runs := ws.map fun w =>
      match w.splitOn ":" with
      | [n, steps] => (⟨n.toNat!, (steps.splitOn ",").filterMap String.toNat?⟩ : Diverge.Run)
      | _ => ⟨0, []⟩
    let first := match Diverge.firstFork runs (Diverge.longest runs) 0 with
      | none => "-"
      | some (i, bs) => s!"{i} {stepName (i + 1)} " ++ ";".intercalate (bs.map fun b =>
          ",".intercalate (b.2.map fun r => toString r.name) ++ if b.1.isSome then "" else "!")
    "/".intercalate (first :: (Diverge.listing runs).map divergeLine)
  | "path" :: s :: t :: ws =>
    let (nodes, adj) := arcs ws
    let list := fun (xs : List Nat) => if xs.isEmpty then "-" else ",".intercalate (xs.map toString)
    match Shortest.shortest Shortest.whole adj nodes s.toNat! t.toNat! with
    | some (ns, es, some c) => s!"{c} {list ns} {list es}"
    | _ => "none"
  | ["cmpif", x, b] => ordWord (Compare.ct x.toInt! (Compare.decode b.toNat!))
  | ["pcmpif", x, b] => match Compare.specPartial x.toInt! (Compare.decode b.toNat!) with
    | some o => ordWord o
    | none => "none"
  | ["sse", s] => sseText (bytes s)
  | ["tool", s, t, n] =>
    let text := fun w => ((String.fromUTF8? (ByteArray.mk ((bytes w).map (·.toUInt8)).toArray)).getD "").toList
    verdict (Tools.names (text s) (text t) (text n))
  | "runs" :: ws => " ".intercalate (runsText {} ws)
  | "key" :: p :: r :: bs =>
    hex (Canon.childInput (bytes p) ⟨canonRole r, bs.filterMap canonBlock⟩)
  | "keyof" :: ps => hex (Canon.ofInput (ps.map bytes))
  | "positions" :: ids => fields (Canon.positions [] ids)
  | "json" :: ws => hexText (Json.sortedJson (jsonValue ws).1)
  | "history" :: ws => " ".intercalate (counterRun ({}, {}) [] ws)
  | "wal" :: ss => " ".intercalate (walRun (Wal.opened []) 0 ss)
  | ["starts", b, t, f, n] => verdict (Gate.starts ⟨flag b, tokenWord t, flag f, flag n⟩)
  | ["admit", b, t, f, n, a, o, fwd, g] =>
    verdict (Gate.admits ⟨flag b, tokenWord t, flag f, flag n⟩ (access a) ⟨origin o, flag fwd, tokenWord g⟩)
  | ["page", b, t, f, n, pt, fwd, peer, host] =>
    verdict (Gate.carriesToken ⟨flag b, tokenWord t, flag f, flag n⟩ (flag pt) (flag fwd) (flag peer)
      (flag host))
  | ["relays", peer, fwd, host, o] => verdict (Gate.relays (flag peer) (flag fwd) (flag host) (origin o))
  | "counted" :: here :: peer :: ls =>
    addrText (Gate.key client (flag here) (addrWord peer) (ls.map fun l => (bytes l).map Char.ofNat))
  | ["block", a] => addrText (Gate.block (addrWord a))
  | "guesses" :: ws => " ".intercalate ((Gate.verdicts Gate.empty (ws.filterMap guess)).map met)
  | _ => s!"unknown request: {line}"

/-- Answers every line of stdin. -/
partial def main : IO Unit := do
  let stdin ← IO.getStdin
  let stdout ← IO.getStdout
  let rec loop : IO Unit := do
    let line ← stdin.getLine
    if line.isEmpty then return
    stdout.putStrLn (answer line)
    loop
  loop
  stdout.flush
