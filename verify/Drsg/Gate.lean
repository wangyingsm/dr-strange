/-!
Who the server answers, and how fast a token can be guessed: `SharedToken`,
`ReadOnlyAuthorizer` and `FailedAuthLimiter` in `crates/dr-strange-web/src/auth.rs`,
`check_bind_policy`, `credentials_of`, `throttle_key` and `auth_throttle` in
`server.rs`, `may_inject_token` in `assets.rs` and `guard` in `replay.rs`.

The claims: a request is admitted exactly where it presents the token, or no
token is set and it is a page this machine served on a loopback listener with no
proxy between (`admits_iff`), so nothing from the network gets in without the
token (`network_needs_the_token`); the replay routes, which take no token, answer
exactly the callers on this machine (`relay_iff`); behind a proxy a guess is
counted against the address the proxy saw, whatever the client sent
(`counted_as_the_proxy_saw`), an IPv6 client by its /64 and an IPv4 one by itself
(`same_block_iff`, `block_v4_iff`); and an address that never presents the token gets
at most 301 guesses a day (`guesses_a_day`). Before the fixes a proxied request
opened the replay routes (`a_proxy_was_let_in`) and a client chose the address
it was counted as (`the_client_chose`).
-/

namespace Drsg.Gate

set_option linter.unusedSimpArgs false

/-! ## Who is admitted -/

/-- What a request's `Origin` header is: absent, loopback, a configured origin
off loopback, or any other. -/
inductive Origin where
  | absent | loopback | network | foreign
  deriving DecidableEq

/-- What a method needs. -/
inductive Access where
  | read | write | admin
  deriving DecidableEq

/-- What a server is started with. -/
structure Server where
  /-- The listener is on a loopback address. -/
  loopbackBind : Bool
  /-- `DRSG_TOKEN`, as bytes. -/
  token : Option (List Nat)
  /-- `serve --follow`. -/
  follower : Bool
  /-- An allowed origin is off loopback. -/
  networkOrigins : Bool

/-- What a request shows. -/
structure Req where
  /-- Its `Origin`. -/
  origin : Origin
  /-- It carries a header a proxy adds. -/
  forwarded : Bool
  /-- The token it presents. -/
  bearer : Option (List Nat)

/-- The token a server checks: an empty one is none. -/
def secret (s : Server) : Option (List Nat) := s.token.filter (fun t => !t.isEmpty)

/-- `check_bind_policy`: whether the server starts at all. -/
def starts (s : Server) : Bool := (secret s).isSome || (s.loopbackBind && !s.networkOrigins)

/-- `ct_eq`: every byte's difference gathered, none skipped. -/
def ctEq (a b : List Nat) : Bool :=
  a.length == b.length && (a.zip b).foldl (fun d p => d ||| (p.1 ^^^ p.2)) 0 == 0

/-- `SharedToken::token_ok`. -/
def tokenOk (s : Server) (r : Req) : Bool :=
  match secret s, r.bearer with
  | some want, some got => ctEq want got
  | _, _ => false

/-- `local_ui_for`: this machine's own page. -/
def localUi (s : Server) (r : Req) : Bool :=
  s.loopbackBind && r.origin == .loopback && !r.forwarded

/-- `credentials_of`, then `allows` through `ReadOnlyAuthorizer` on a replica. -/
def admits (s : Server) (a : Access) (r : Req) : Bool :=
  r.origin != .foreign && (!s.follower || a == .read) &&
    (tokenOk s r || (s.loopbackBind && (secret s).isNone && localUi s r))

/-- `may_inject_token`: whether the page may carry the token. -/
def carriesToken (s : Server) (pageToken forwarded peerLoopback hostLoopback : Bool) : Bool :=
  pageToken && s.loopbackBind && !s.networkOrigins && !forwarded && peerLoopback && hostLoopback

/-- `guard`: whether the replay routes answer. -/
def relays (peerLoopback forwarded hostLoopback : Bool) (o : Origin) : Bool :=
  peerLoopback && !forwarded && hostLoopback && o == .absent

/-- `guard` before the fix: a proxy's headers were not read. -/
def relayedBefore (peerLoopback _forwarded hostLoopback : Bool) (o : Origin) : Bool :=
  peerLoopback && hostLoopback && o == .absent

/-- Two numbers differ in no bit exactly where they are one. -/
theorem xor_zero (a b : Nat) : a ^^^ b = 0 ↔ a = b := by
  constructor
  · intro h
    apply Nat.eq_of_testBit_eq
    intro i
    have := congrArg (fun n => n.testBit i) h
    simpa [Nat.testBit_xor] using this
  · rintro rfl; exact Nat.xor_self a

/-- Gathering differences gives none exactly where there were none. -/
theorem gather_zero (ps : List (Nat × Nat)) (d : Nat) :
    ps.foldl (fun d p => d ||| (p.1 ^^^ p.2)) d = 0 ↔ d = 0 ∧ ∀ p ∈ ps, p.1 = p.2 := by
  induction ps generalizing d with
  | nil => simp
  | cons p ps ih =>
    simp only [List.foldl_cons, ih, Nat.or_eq_zero_iff, xor_zero, List.mem_cons,
      forall_eq_or_imp, and_assoc]

/-- The constant-time comparison is equality. -/
theorem ctEq_iff (a b : List Nat) : ctEq a b = true ↔ a = b := by
  simp only [ctEq, Bool.and_eq_true, beq_iff_eq, gather_zero, true_and]
  induction a generalizing b with
  | nil => cases b <;> simp
  | cons x a ih =>
    cases b with
    | nil => simp
    | cons y b =>
      have := ih b
      simp only [List.length_cons, Nat.add_right_cancel_iff, List.zip_cons_cons, List.mem_cons,
        forall_eq_or_imp, List.cons.injEq]
      constructor
      · rintro ⟨h1, h2, h3⟩; exact ⟨h2, this.1 ⟨h1, h3⟩⟩
      · rintro ⟨h1, h2⟩; exact ⟨(this.2 h2).1, h1, (this.2 h2).2⟩

/-- `token_ok` holds exactly where a token is set and the request presents it. -/
theorem tokenOk_iff (s : Server) (r : Req) :
    tokenOk s r = true ↔ ∃ t, secret s = some t ∧ r.bearer = some t := by
  unfold tokenOk
  cases secret s <;> cases r.bearer <;> simp [ctEq_iff]
  exact ⟨fun h => h.symm, fun h => h.symm⟩

/-- A request is admitted exactly where its origin is allowed, it asks no more
than a read of a replica, and it presents the token, or none is set and it is
this machine's own page. -/
theorem admits_iff (s : Server) (a : Access) (r : Req) :
    admits s a r = true ↔ r.origin ≠ .foreign ∧ (s.follower = true → a = .read) ∧
      ((∃ t, secret s = some t ∧ r.bearer = some t) ∨
        (secret s = none ∧ s.loopbackBind = true ∧ r.origin = .loopback ∧ r.forwarded = false)) := by
  rw [← tokenOk_iff]
  unfold admits localUi
  cases tokenOk s r <;> cases s.follower <;> cases s.loopbackBind <;> cases r.forwarded <;>
    cases secret s <;> cases r.origin <;> cases a <;> simp

/-- Nothing that shows it is from the network is admitted without the token. -/
theorem network_needs_the_token (s : Server) (a : Access) (r : Req)
    (net : s.loopbackBind = false ∨ r.forwarded = true ∨ r.origin ≠ .loopback)
    (h : admits s a r = true) : ∃ t, secret s = some t ∧ r.bearer = some t := by
  obtain ⟨_, _, h | ⟨_, h1, h2, h3⟩⟩ := (admits_iff s a r).1 h
  · exact h
  · rcases net with n | n | n
    · rw [h1] at n; cases n
    · rw [h3] at n; cases n
    · exact absurd h2 n

/-- A server that starts with no token listens on loopback and names no origin
off it. -/
theorem tokenless_is_local (s : Server) (h : starts s = true) (n : secret s = none) :
    s.loopbackBind = true ∧ s.networkOrigins = false := by
  simpa [starts, n] using h

/-- A replica admits no write, token or not. -/
theorem a_replica_only_reads (s : Server) (a : Access) (r : Req) (f : s.follower = true)
    (h : admits s a r = true) : a = .read := ((admits_iff s a r).1 h).2.1 f

/-- The page carries the token only to a browser on this machine. -/
theorem carriesToken_iff (s : Server) (pt fwd peer host : Bool) :
    carriesToken s pt fwd peer host = true ↔ pt = true ∧ s.loopbackBind = true ∧
      s.networkOrigins = false ∧ fwd = false ∧ peer = true ∧ host = true := by
  simp [carriesToken, and_assoc]

/-- The replay routes answer exactly a caller on this machine that no proxy
stands before and that is not a page. -/
theorem relay_iff (peer fwd host : Bool) (o : Origin) :
    relays peer fwd host o = true ↔ peer = true ∧ fwd = false ∧ host = true ∧ o = .absent := by
  simp [relays, and_assoc]

/-- Why a proxy's headers are read: a proxy on this machine that sends a loopback
`Host` was let in. -/
theorem a_proxy_was_let_in : relayedBefore true true true .absent = true ∧
    relays true true true .absent = false := by decide

/-! ## Which address a guess is counted against -/

/-- Text, as the ASCII a header holds. -/
abbrev Str := List Char

/-- The last comma-separated entry: `rsplit(',').next()`. -/
def lastEntry : Str → Str
  | [] => []
  | c :: cs => if ',' ∈ cs then lastEntry cs else if c = ',' then cs else c :: cs

/-- The blanks a header value may hold. -/
def blank (c : Char) : Bool := c == ' ' || c == '\t'

/-- `str::trim`. -/
def trim (s : Str) : Str := ((s.dropWhile blank).reverse.dropWhile blank).reverse

/-- An address, as the number its bits write. -/
inductive Addr where
  | v4 (n : Nat) | v6 (n : Nat)
  deriving DecidableEq

/-- `throttle_block`: an IPv4 address, mapped into IPv6 or not, is itself; any
other IPv6 one is the first of its /64. -/
def block : Addr → Addr
  | .v4 n => .v4 n
  | .v6 n => if n / 2 ^ 32 = 0xffff then .v4 (n % 2 ^ 32) else .v6 (n / 2 ^ 64 * 2 ^ 64)

/-- `throttle_key`: the block of the peer, or behind a proxy on this machine the last entry of
the last `X-Forwarded-For` line. -/
def key (parse : Str → Option Addr) (peerLoopback : Bool) (peer : Addr) (lines : List Str) : Addr :=
  block (if peerLoopback then
    match lines.getLast? with
    | some l => (parse (trim (lastEntry l))).getD peer
    | none => peer
  else peer)

/-- Two IPv6 addresses are counted as one exactly where they share a /64. -/
theorem same_block_iff (m n : Nat) (hm : m / 2 ^ 32 ≠ 0xffff) (hn : n / 2 ^ 32 ≠ 0xffff) :
    block (.v6 m) = block (.v6 n) ↔ m / 2 ^ 64 = n / 2 ^ 64 := by
  simp only [block, hm, hn, ite_false, Addr.v6.injEq]
  omega

/-- An IPv4 address is counted with nothing but its own IPv6 form. -/
theorem block_v4_iff (a : Addr) (n : Nat) (hn : n < 2 ^ 32) :
    block a = .v4 n ↔ a = .v4 n ∨ a = .v6 (0xffff * 2 ^ 32 + n) := by
  cases a with
  | v4 m => simp [block]
  | v6 m =>
    simp only [block]
    split
    · simp only [Addr.v4.injEq, Addr.v6.injEq, reduceCtorEq, false_or]; omega
    · simp only [Addr.v6.injEq, reduceCtorEq, false_or, false_iff]; omega

/-- Why IPv4 is told apart first: every IPv4 address in its IPv6 form is in one
/64, so one guesser would have locked all of them out. -/
theorem mapped_share_a_block (m n : Nat) (hm : m < 2 ^ 32) (hn : n < 2 ^ 32) :
    (0xffff * 2 ^ 32 + m) / 2 ^ 64 = (0xffff * 2 ^ 32 + n) / 2 ^ 64 := by omega

/-- `throttle_key` before the fix: the first line. -/
def keyBefore {α : Type} (parse : Str → Option α) (peerLoopback : Bool) (peer : α)
    (lines : List Str) : α :=
  if peerLoopback then
    match lines.head? with
    | some l => (parse (trim (lastEntry l))).getD peer
    | none => peer
  else peer

/-- An entry with no comma is its own last entry. -/
theorem lastEntry_self (e : Str) (h : ',' ∉ e) : lastEntry e = e := by
  cases e with
  | nil => rfl
  | cons c cs =>
    simp only [List.mem_cons, not_or] at h
    simp [lastEntry, h.2, Ne.symm h.1]

/-- The last entry is what follows the last comma. -/
theorem lastEntry_append (l e : Str) (h : ',' ∉ e) : lastEntry (l ++ ',' :: e) = e := by
  induction l with
  | nil => simp [lastEntry, h]
  | cons c cs ih => simp [lastEntry, ih]

/-- Nothing is dropped from text that starts with no blank. -/
theorem dropWhile_self (e : Str) (h : ∀ c ∈ e, blank c = false) : e.dropWhile blank = e := by
  cases e with
  | nil => rfl
  | cons c cs => simp [List.dropWhile, h c (List.mem_cons_self ..)]

/-- Trimming leaves text with no blanks alone. -/
theorem trim_self (e : Str) (h : ∀ c ∈ e, blank c = false) : trim e = e := by
  rw [trim, dropWhile_self e h, dropWhile_self _ (by simpa using h), List.reverse_reverse]

/-- Behind a proxy on this machine a guess is counted against the block of the
address the proxy names, whatever the client sent before it: whether the proxy adds a line
of its own or extends the last one. -/
theorem counted_as_the_proxy_saw (parse : Str → Option Addr) (peer a : Addr) (e : Str)
    (comma : ',' ∉ e) (blanks : ∀ c ∈ e, blank c = false) (ok : parse e = some a)
    (sent : List Str) (l : Str) :
    key parse true peer (sent ++ [e]) = block a ∧
      key parse true peer (sent ++ [l ++ ',' :: ' ' :: e]) = block a := by
  have c' : ',' ∉ ' ' :: e := by simp [comma]
  have t : trim (' ' :: e) = e := by
    have := trim_self e blanks
    simpa [trim, List.dropWhile, blank] using this
  constructor
  · simp [key, lastEntry_self e comma, trim_self e blanks, ok]
  · simp [key, lastEntry_append l _ c', t, ok]

/-- A client that connects from elsewhere is its own block, whatever it sent. -/
theorem a_remote_peer_is_itself (parse : Str → Option Addr) (peer : Addr) (lines : List Str) :
    key parse false peer lines = block peer := rfl

/-- Why the last line is read: a proxy that adds a line of its own left the
client's first, and the client was counted as whatever it wrote there. -/
theorem the_client_chose {α : Type} (parse : Str → Option α) (peer forged : α) (f e : Str)
    (comma : ',' ∉ f) (blanks : ∀ c ∈ f, blank c = false) (ok : parse f = some forged) :
    keyBefore parse true peer [f, e] = forged := by
  simp [keyBefore, lastEntry_self f comma, trim_self f blanks, ok]

/-! ## How fast a token can be guessed -/

/-- What the throttle keeps of an address; times are in milliseconds. -/
structure Strikes where
  /-- Wrong tokens presented. -/
  failures : Nat
  /-- When the wait it serves ends. -/
  lockedUntil : Option Nat

/-- The throttle's table. -/
abbrev Table := Nat → Option Strikes

/-- The table before anyone has guessed. -/
def empty : Table := fun _ => none

/-- A token presented: from which address, when, and whether it is the right one. -/
structure Try where
  /-- The address. -/
  peer : Nat
  /-- The time. -/
  at_ : Nat
  /-- It is the token. -/
  right : Bool

/-- What a presented token meets. -/
inductive Verdict where
  | locked (wait : Nat) | passed | wrong | throttled (wait : Nat)
  deriving DecidableEq

/-- The wait the `n`-th wrong token earns: none for five, then 1 s doubling to
five minutes. -/
def wait (n : Nat) : Nat := if n < 6 then 0 else min (2 ^ min (n - 6) 20) 300 * 1000

/-- How much longer an address waits (`locked_for`). -/
def lockedFor (tb : Table) (p now : Nat) : Option Nat :=
  match (tb p).bind Strikes.lockedUntil with
  | some u => if u > now then some (u - now) else none
  | none => none

/-- One entry of the table replaced. -/
def put (tb : Table) (p : Nat) (s : Option Strikes) : Table := fun q => if q = p then s else tb q

/-- `failed`: the entry after one more wrong token. -/
def strike (old : Option Strikes) (now : Nat) : Strikes :=
  let n := (old.map Strikes.failures).getD 0 + 1
  ⟨n, if n < 6 then old.bind Strikes.lockedUntil else some (now + wait n)⟩

/-- `auth_throttle`: a waiting address is turned away unread, the right token
clears its strikes, and a wrong one adds to them. -/
def step (tb : Table) (e : Try) : Table × Verdict :=
  match lockedFor tb e.peer e.at_ with
  | some w => (tb, .locked w)
  | none =>
    if e.right then (put tb e.peer none, .passed)
    else
      let s := strike (tb e.peer) e.at_
      (put tb e.peer (some s), if s.failures < 6 then .wrong else .throttled (wait s.failures))

/-- What each try meets, in order. -/
def verdicts : Table → List Try → List Verdict
  | _, [] => []
  | tb, e :: es => (step tb e).2 :: verdicts (step tb e).1 es

/-- How many of `p`'s tokens were compared with the real one. -/
def compared (p : Nat) : Table → List Try → Nat
  | _, [] => 0
  | tb, e :: es =>
    (if e.peer = p ∧ lockedFor tb p e.at_ = none then 1 else 0) + compared p (step tb e).1 es

/-- The tries run forward in time from `now` and end by `last`. -/
def Timed : Nat → Nat → List Try → Prop
  | now, last, [] => now ≤ last
  | now, last, e :: es => now ≤ e.at_ ∧ Timed e.at_ last es

/-- The waits the first `n` wrong tokens earn, together. -/
def cost : Nat → Nat
  | 0 => 0
  | n + 1 => cost n + wait (n + 1)

/-- No wait is longer than five minutes. -/
theorem wait_le (n : Nat) : wait n ≤ 300000 := by
  unfold wait; split <;> omega

/-- One address's tries leave every other address's entry alone. -/
theorem others_are_untouched (tb : Table) (e : Try) (q : Nat) (h : q ≠ e.peer) :
    (step tb e).1 q = tb q := by
  unfold step
  split
  · rfl
  · split <;> simp [put, h]

/-- The right token, once read, clears the address's strikes. -/
theorem the_token_clears (tb : Table) (e : Try) (r : e.right = true)
    (free : lockedFor tb e.peer e.at_ = none) : (step tb e).1 e.peer = none := by
  simp [step, free, r, put]

/-- What holds of `p` after `n` wrong tokens: the waits they earned are over by
now, or by when its wait ends. -/
def Served (start n now : Nat) (s : Option Strikes) : Prop :=
  (s.map Strikes.failures).getD 0 = n ∧ start ≤ now ∧
    (start + cost n ≤ now ∨ ∃ u, s.bind Strikes.lockedUntil = some u ∧ start + cost n ≤ u)

/-- The tries end no earlier than the last begins. -/
theorem timed_le (es : List Try) : ∀ now last, Timed now last es → now ≤ last := by
  induction es with
  | nil => intro now last h; exact h
  | cons e es ih => intro now last h; exact Nat.le_trans h.1 (ih _ _ h.2)

/-- Later is no worse. -/
theorem served_later (start n now later : Nat) (s : Option Strikes) (h : now ≤ later)
    (sv : Served start n now s) : Served start n later s := by
  obtain ⟨h1, h2, h3⟩ := sv
  exact ⟨h1, Nat.le_trans h2 h, h3.imp (fun x => Nat.le_trans x h) id⟩

/-- An address not waiting has served every wait it earned. -/
theorem served_free (start n : Nat) (tb : Table) (p t : Nat) (free : lockedFor tb p t = none)
    (sv : Served start n t (tb p)) : start + cost n ≤ t := by
  obtain ⟨_, _, h | ⟨u, hu, h⟩⟩ := sv
  · exact h
  · unfold lockedFor at free
    rw [hu] at free
    simp only at free
    split at free
    · cases free
    · omega

/-- One more wrong token earns one more wait. -/
theorem served_strike (start n t : Nat) (s : Option Strikes) (sv : Served start n t s)
    (h : start + cost n ≤ t) : Served start (n + 1) t (some (strike s t)) := by
  obtain ⟨h1, h2, _⟩ := sv
  refine ⟨by simp [strike, h1], h2, ?_⟩
  by_cases hn : n + 1 < 6
  · left; simp [cost, wait, hn]; exact h
  · right; exact ⟨t + wait (n + 1), by simp [strike, h1, hn], by simp [cost]; omega⟩

/-- The count of compared tokens is paid for in waits. -/
theorem compared_cost (start p : Nat) (es : List Try) : ∀ (tb : Table) (n now last : Nat),
    Served start n now (tb p) → Timed now last es → (∀ e ∈ es, e.peer = p → e.right = false) →
    compared p tb es = 0 ∨ start + cost (n + compared p tb es - 1) ≤ last := by
  induction es with
  | nil => intro tb n now last _ _ _; exact Or.inl rfl
  | cons e es ih =>
    intro tb n now last sv tm wr
    obtain ⟨h1, h2⟩ := tm
    have wr' : ∀ x ∈ es, x.peer = p → x.right = false := fun x hx => wr x (List.mem_cons_of_mem _ hx)
    have sv' := served_later _ _ _ _ _ h1 sv
    by_cases hp : e.peer = p
    · cases hl : lockedFor tb p e.at_ with
      | some w =>
        have hs : (step tb e).1 = tb := by simp [step, hp, hl]
        have := ih tb n e.at_ last sv' h2 wr'
        simpa [compared, hl, hs] using this
      | none =>
        have free := served_free _ _ _ _ _ hl sv'
        have hs : (step tb e).1 p = some (strike (tb p) e.at_) := by
          simp [step, hp, hl, wr e (List.mem_cons_self ..) hp, put]
        have := ih (step tb e).1 (n + 1) e.at_ last (by rw [hs]; exact served_strike _ _ _ _ sv' free)
          h2 wr'
        have le := timed_le es _ _ h2
        right
        simp only [compared, hp, hl, and_self, ite_true]
        rcases this with h0 | h0
        · rw [h0]; simp; omega
        · have : n + (1 + compared p (step tb e).1 es) - 1 = n + 1 + compared p (step tb e).1 es - 1 := by
            omega
          rw [this]; exact h0
    · have hs := others_are_untouched tb e p (fun h => hp h.symm)
      have := ih (step tb e).1 n e.at_ last (by rw [hs]; exact sv') h2 wr'
      simpa [compared, hp] using this

/-- From the fifteenth wrong token on, each costs five minutes. -/
theorem cost_far (m : Nat) : cost (14 + m) = 511000 + 300000 * m := by
  induction m with
  | zero => decide
  | succ m ih =>
    have hw : wait (14 + m + 1) = 300000 := by
      have h1 : 2 ^ 9 ≤ 2 ^ min (14 + m + 1 - 6) 20 := Nat.pow_le_pow_right (by omega) (by omega)
      have h2 : ¬ 14 + m + 1 < 6 := by omega
      simp only [wait, h2, ite_false]
      omega
    show cost (14 + m) + wait (14 + m + 1) = _
    rw [ih, hw]; omega

/-- An address that never presents the token has at most 301 guesses compared in
any day, whoever else is guessing. -/
theorem guesses_a_day (p start last : Nat) (es : List Try) (tm : Timed start last es)
    (day : last ≤ start + 86400000) (wr : ∀ e ∈ es, e.peer = p → e.right = false) :
    compared p empty es ≤ 301 := by
  rcases compared_cost start p es empty 0 start last ⟨rfl, Nat.le_refl _, Or.inl (by simp [cost])⟩ tm wr with
    h | h
  · omega
  · rcases Nat.lt_or_ge 301 (compared p empty es) with g | g
    · obtain ⟨m, hm⟩ : ∃ m, 0 + compared p empty es - 1 = 14 + m := ⟨compared p empty es - 15, by omega⟩
      rw [hm, cost_far] at h
      omega
    · exact g

end Drsg.Gate
