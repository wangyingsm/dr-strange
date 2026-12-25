/-!
Calendar days as epoch days: `days_from_civil`, `civil_from_days`,
`days_in_month` and `civil_date` in `crates/dr-strange-core/src/time.rs`
(Hinnant's algorithms), and the instant `epoch_ms_to_rfc3339` writes.

The model divides as Rust does, truncating (`Int.tdiv`); the code makes its two
signed divisions floor by subtracting first, which `floor400` and
`floor146097` prove.

The claims: every valid date maps to a day number that maps back to it
(`from_to`), and every day number maps to a valid date that maps back to it
(`to_from`), so the two are inverse bijections between valid dates and all
integers; and an instant written to the second reads back as that second
(`written_reads_back`). Before validation, `2023-02-30` was accepted and read
as `2023-03-02` (`feb_30_was_march_2`).
-/

namespace Drsg.Calendar

/-- `days_from_civil`. -/
def fromCivil (year month day : Int) : Int :=
  let y := if month ≤ 2 then year - 1 else year
  let era := (if y ≥ 0 then y else y - 399).tdiv 400
  let yoe := y - era * 400
  let mp := (month + 9).tmod 12
  let doy := (153 * mp + 2).tdiv 5 + day - 1
  let doe := yoe * 365 + yoe.tdiv 4 - yoe.tdiv 100 + doy
  era * 146097 + doe - 719468

/-- `civil_from_days`. -/
def toCivil (days : Int) : Int × Int × Int :=
  let z := days + 719468
  let era := (if z ≥ 0 then z else z - 146096).tdiv 146097
  let doe := z - era * 146097
  let yoe := (doe - doe.tdiv 1460 + doe.tdiv 36524 - doe.tdiv 146096).tdiv 365
  let doy := doe - (365 * yoe + yoe.tdiv 4 - yoe.tdiv 100)
  let mp := (5 * doy + 2).tdiv 153
  let day := doy - (153 * mp + 2).tdiv 5 + 1
  let month := if mp < 10 then mp + 3 else mp - 9
  let year := yoe + era * 400 + (if month ≤ 2 then 1 else 0)
  (year, month, day)

/-- A leap year: `% 4`, `% 100` and `% 400` are zero for truncating and
flooring division alike. -/
def leap (y : Int) : Bool := y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)

/-- `days_in_month`. -/
def dim (y m : Int) : Int :=
  if m = 2 then (if leap y then 29 else 28)
  else if m = 4 ∨ m = 6 ∨ m = 9 ∨ m = 11 then 30 else 31

/-- What `civil_date` accepts of the numbers it reads. -/
def Valid (y m d : Int) : Prop := 1 ≤ m ∧ m ≤ 12 ∧ 1 ≤ d ∧ d ≤ dim y m

/-- Whether a date is valid can be computed. -/
instance (y m d : Int) : Decidable (Valid y m d) := by unfold Valid; infer_instance

/-! ## A year from March -/

/-- Month and day of a day of a March-based year, as `civil_from_days` reads it. -/
def md (doy : Int) : Int × Int :=
  let mp := (5 * doy + 2) / 153
  let day := doy - (153 * mp + 2) / 5 + 1
  ((if mp < 10 then mp + 3 else mp - 9), day)

/-- The day of a March-based year of a month and day, as `days_from_civil` counts it. -/
def doyOf (m d : Int) : Int := (153 * ((m + 9) % 12) + 2) / 5 + d - 1

/-- The longest a month can be. -/
def dimMax (m : Int) : Int := if m = 2 then 29 else if m = 4 ∨ m = 6 ∨ m = 9 ∨ m = 11 then 30 else 31

/-- Every day of a March-based year is a month and day that counts back to it;
Feb 29 is its last day. -/
theorem md_table : ∀ i : Nat, i < 366 →
    let p := md i
    1 ≤ p.1 ∧ p.1 ≤ 12 ∧ 1 ≤ p.2 ∧ p.2 ≤ dimMax p.1 ∧ doyOf p.1 p.2 = i ∧
    (p.1 = 2 ∧ p.2 = 29 → i = 365) ∧ (p.1 ≤ 2 ↔ 306 ≤ (i : Int)) := by decide +kernel

/-- One month and day: if it can exist, its day of the year reads back to it. -/
def doyOk (m d : Int) : Bool :=
  !decide (d ≤ dimMax m) ||
    (decide (0 ≤ doyOf m d) && decide (doyOf m d ≤ 365) && md (doyOf m d) == (m, d) &&
      (doyOf m d != 365 || (m == 2 && d == 29)))

/-- `doyOk` of every month and day. -/
theorem doy_table_all :
    (List.range 12).all (fun m => (List.range 31).all fun d => doyOk (m + 1) (d + 1)) = true := by
  decide +kernel

/-- Every month and day that can exist counts to a day of the year that reads
back to it. -/
theorem doy_table (m d : Int) (hm : 1 ≤ m ∧ m ≤ 12) (hd : 1 ≤ d ∧ d ≤ dimMax m) :
    0 ≤ doyOf m d ∧ doyOf m d ≤ 365 ∧ md (doyOf m d) = (m, d) ∧
      (doyOf m d = 365 → m = 2 ∧ d = 29) := by
  have hd31 : d ≤ 31 := by unfold dimMax at hd; split at hd <;> (try split at hd) <;> omega
  have h := doy_table_all
  simp only [List.all_eq_true, List.mem_range] at h
  have := h (m - 1).toNat (by omega) (d - 1).toNat (by omega)
  rw [show ((m - 1).toNat : Int) + 1 = m by omega, show ((d - 1).toNat : Int) + 1 = d by omega] at this
  simp only [doyOk, Bool.or_eq_true, Bool.not_eq_true', decide_eq_false_iff_not, Bool.and_eq_true,
    decide_eq_true_eq, beq_iff_eq, bne_iff_ne, ne_eq] at this
  rcases this with h1 | ⟨⟨⟨h1, h2⟩, h3⟩, h4⟩
  · exact absurd hd.2 h1
  · refine ⟨h1, h2, h3, fun h5 => ?_⟩
    rcases h4 with h4 | ⟨h4, h6⟩
    · exact absurd h5 h4
    · exact ⟨h4, h6⟩

/-! ## The era -/

/-- The code's signed division by 400 floors. -/
theorem floor400 (y : Int) : (if y ≥ 0 then y else y - 399).tdiv 400 = y / 400 := by
  split
  · exact Int.tdiv_eq_ediv_of_nonneg (by omega)
  · rw [Int.tdiv_eq_ediv]; simp only [show Int.sign 400 = 1 from rfl]; split <;> omega

/-- The code's signed division by 146097 floors. -/
theorem floor146097 (y : Int) : (if y ≥ 0 then y else y - 146096).tdiv 146097 = y / 146097 := by
  split
  · exact Int.tdiv_eq_ediv_of_nonneg (by omega)
  · rw [Int.tdiv_eq_ediv]; simp only [show Int.sign 146097 = 1 from rfl]; split <;> omega

/-- `days_from_civil` of a date: the era's days, the 400 years' days before its
year, and its day of the year. -/
theorem fromCivil_eq (y m d : Int) (hm : 1 ≤ m) :
    fromCivil y m d =
      let y' := if m ≤ 2 then y - 1 else y
      let yoe := y' - y' / 400 * 400
      y' / 400 * 146097 + (yoe * 365 + yoe / 4 - yoe / 100 + doyOf m d) - 719468 := by
  simp (disch := omega) only [fromCivil, doyOf, floor400, Int.tdiv_eq_ediv_of_nonneg,
    Int.tmod_eq_emod_of_nonneg]

/-- The year of the era `civil_from_days` computes from a day of the era split
into century, 4-year cycle, year of the cycle and day of the year. -/
theorem yoe_of (k q t doy : Int) (hk : 0 ≤ k ∧ k ≤ 3) (hq : 0 ≤ q ∧ q ≤ 24) (ht : 0 ≤ t ∧ t ≤ 3)
    (hd : 0 ≤ doy) (hdoy : doy ≤ 364 ∨ (doy = 365 ∧ t = 3 ∧ (q ≤ 23 ∨ k = 3))) :
    let doe := 36524 * k + 1461 * q + 365 * t + doy
    0 ≤ doe - doe / 1460 + doe / 36524 - doe / 146096 ∧
      (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365 = 100 * k + 4 * q + t := by
  intro doe
  have he : doe / 146096 = if doy = 365 ∧ t = 3 ∧ q = 24 ∧ k = 3 then 1 else 0 := by
    simp only [doe]; split <;> omega
  have hg : doe / 36524 = k + if doy = 365 ∧ t = 3 ∧ q = 24 ∧ k = 3 then 1 else 0 := by
    simp only [doe]; split <;> omega
  have hf : doe / 1460 = 25 * k + q + if 1460 ≤ 24 * k + q + 365 * t + doy then 1 else 0 := by
    simp only [doe]; split <;> omega
  rw [he, hg, hf]
  simp only [doe]
  split <;> split <;> omega

/-- The day of the year `civil_from_days` computes back from the year of the era. -/
theorem doy_of (k q t doy : Int) (hq : 0 ≤ q ∧ q ≤ 24) (ht : 0 ≤ t ∧ t ≤ 3) :
    36524 * k + 1461 * q + 365 * t + doy -
      (365 * (100 * k + 4 * q + t) + (100 * k + 4 * q + t) / 4 - (100 * k + 4 * q + t) / 100) = doy := by
  omega

/-- `civil_from_days` of a day split into its era, century, 4-year cycle, year
of the cycle and day of the year. -/
theorem toCivil_of (n era k q t doy : Int)
    (hn : n + 719468 = era * 146097 + 36524 * k + 1461 * q + 365 * t + doy)
    (hk : 0 ≤ k ∧ k ≤ 3) (hq : 0 ≤ q ∧ q ≤ 24) (ht : 0 ≤ t ∧ t ≤ 3) (hd : 0 ≤ doy)
    (hdoy : doy ≤ 364 ∨ (doy = 365 ∧ t = 3 ∧ (q ≤ 23 ∨ k = 3))) :
    toCivil n = (100 * k + 4 * q + t + era * 400 + (if (md doy).1 ≤ 2 then 1 else 0),
      (md doy).1, (md doy).2) := by
  have hera : (n + 719468) / 146097 = era := by omega
  have hdoe : n + 719468 - era * 146097 = 36524 * k + 1461 * q + 365 * t + doy := by omega
  obtain ⟨hy0, hyoe⟩ := yoe_of k q t doy hk hq ht hd hdoy
  have hD0 : 0 ≤ 36524 * k + 1461 * q + 365 * t + doy := by omega
  have hyn : 0 ≤ 100 * k + 4 * q + t := by omega
  have h5 : 0 ≤ 5 * doy + 2 := by omega
  have hmp : 0 ≤ 153 * ((5 * doy + 2) / 153) + 2 := by omega
  simp only [toCivil, floor146097, hera, hdoe, Int.tdiv_eq_ediv_of_nonneg hD0,
    Int.tdiv_eq_ediv_of_nonneg hy0, hyoe, Int.tdiv_eq_ediv_of_nonneg hyn,
    doy_of k q t doy hq ht, Int.tdiv_eq_ediv_of_nonneg h5, Int.tdiv_eq_ediv_of_nonneg hmp, md]
  rfl

/-- A day number split as `toCivil_of` takes it. -/
theorem split_days (n : Int) : ∃ era k q t doy,
    n + 719468 = era * 146097 + 36524 * k + 1461 * q + 365 * t + doy ∧
    (0 ≤ k ∧ k ≤ 3) ∧ (0 ≤ q ∧ q ≤ 24) ∧ (0 ≤ t ∧ t ≤ 3) ∧ 0 ≤ doy ∧
    (doy ≤ 364 ∨ (doy = 365 ∧ t = 3 ∧ (q ≤ 23 ∨ k = 3))) := by
  refine ⟨(n + 719468) / 146097, ?_⟩
  generalize hdoe : n + 719468 - (n + 719468) / 146097 * 146097 = doe
  have hb : 0 ≤ doe ∧ doe < 146097 := by omega
  generalize hk : min (doe / 36524) 3 = k
  generalize hr : doe - 36524 * k = r
  have hr' : 0 ≤ r ∧ (r < 36524 ∨ (r = 36524 ∧ k = 3)) := by omega
  generalize hs : r % 1461 = s
  generalize ht : min (s / 365) 3 = t
  refine ⟨k, r / 1461, t, s - 365 * t, by omega, by omega, by omega, by omega, by omega, ?_⟩
  omega

/-- A leap year is what `leap` says, in terms of the remainders. -/
theorem leap_iff (y : Int) : leap y = true ↔ y % 4 = 0 ∧ (y % 100 ≠ 0 ∨ y % 400 = 0) := by
  simp [leap]

/-- `days_from_civil` of what `toCivil_of` returns is the day it was given. -/
theorem from_of (n era k q t doy : Int)
    (hn : n + 719468 = era * 146097 + 36524 * k + 1461 * q + 365 * t + doy)
    (hk : 0 ≤ k ∧ k ≤ 3) (hq : 0 ≤ q ∧ q ≤ 24) (ht : 0 ≤ t ∧ t ≤ 3) (hd : 0 ≤ doy)
    (hdoy : doy ≤ 365) :
    fromCivil (100 * k + 4 * q + t + era * 400 + (if (md doy).1 ≤ 2 then 1 else 0))
      (md doy).1 (md doy).2 = n := by
  have tab := md_table doy.toNat (by omega)
  rw [show ((doy.toNat : Nat) : Int) = doy by omega] at tab
  obtain ⟨hm1, _, _, _, hback, _, _⟩ := tab
  rw [fromCivil_eq _ _ _ hm1]
  simp only [hback]
  have hy : (if (md doy).1 ≤ 2 then 100 * k + 4 * q + t + era * 400 + (if (md doy).1 ≤ 2 then 1 else 0) - 1
      else 100 * k + 4 * q + t + era * 400 + (if (md doy).1 ≤ 2 then 1 else 0)) =
      100 * k + 4 * q + t + era * 400 := by split <;> simp_all
  simp only [hy]
  have h4 : (100 * k + 4 * q + t + era * 400) / 400 = era := by omega
  simp only [h4]
  have hyoe : 100 * k + 4 * q + t + era * 400 - era * 400 = 100 * k + 4 * q + t := by omega
  simp only [hyoe]
  omega

/-- Every day number is a valid date that counts back to it. -/
theorem to_from (n : Int) :
    Valid (toCivil n).1 (toCivil n).2.1 (toCivil n).2.2 ∧
      fromCivil (toCivil n).1 (toCivil n).2.1 (toCivil n).2.2 = n := by
  obtain ⟨era, k, q, t, doy, hn, hk, hq, ht, hd, hdoy⟩ := split_days n
  rw [toCivil_of n era k q t doy hn hk hq ht hd hdoy]
  refine ⟨?_, from_of n era k q t doy hn hk hq ht hd (by omega)⟩
  have tab := md_table doy.toNat (by omega)
  rw [show ((doy.toNat : Nat) : Int) = doy by omega] at tab
  obtain ⟨hm1, hm2, hd1, hdmax, _, h29, hfeb⟩ := tab
  refine ⟨hm1, hm2, hd1, ?_⟩
  simp only
  by_cases h2 : (md doy).1 = 2
  · have hle : (md doy).1 ≤ 2 := by omega
    simp only [dim, dimMax, h2, ite_true] at hdmax ⊢
    rw [h2] at h29 hle
    simp only [hle, ite_true]
    split
    · omega
    · rename_i hl
      by_cases h29' : (md doy).2 = 29
      · have h365 := h29 ⟨rfl, h29'⟩
        exfalso; apply hl
        rw [leap_iff]
        omega
      · omega
  · unfold dim dimMax at *
    simp only [h2, ite_false] at hdmax ⊢
    exact hdmax

/-- Every valid date counts to a day number that reads back to it. -/
theorem from_to (y m d : Int) (h : Valid y m d) : toCivil (fromCivil y m d) = (y, m, d) := by
  obtain ⟨hm1, hm2, hd1, hd2⟩ := h
  have hmax : d ≤ dimMax m := by
    unfold dim at hd2; unfold dimMax; split at hd2 <;> (try split at hd2) <;> simp_all <;> omega
  obtain ⟨h0, h365, hmd, hfeb⟩ := doy_table m d ⟨hm1, hm2⟩ ⟨hd1, hmax⟩
  rw [fromCivil_eq _ _ _ hm1]
  simp only
  generalize hy' : (if m ≤ 2 then y - 1 else y) = y'
  generalize hera : y' / 400 = era
  generalize hyoe : y' - era * 400 = yoe
  have hyb : 0 ≤ yoe ∧ yoe ≤ 399 := by omega
  have hleap : doyOf m d = 365 → (yoe + 1) % 4 = 0 ∧ ((yoe + 1) % 100 ≠ 0 ∨ (yoe + 1) % 400 = 0) := by
    intro h
    obtain ⟨rfl, rfl⟩ := hfeb h
    unfold dim at hd2
    simp only [ite_true] at hd2
    split at hd2
    · rename_i hl
      rw [leap_iff] at hl
      simp only [show (2 : Int) ≤ 2 by omega, ite_true] at hy'
      omega
    · omega
  have key := toCivil_of (era * 146097 + (yoe * 365 + yoe / 4 - yoe / 100 + doyOf m d) - 719468) era
    (yoe / 100) (yoe % 100 / 4) (yoe % 4) (doyOf m d) (by omega) (by omega) (by omega) (by omega) h0
    (by omega)
  rw [key, hmd]
  have : 100 * (yoe / 100) + 4 * (yoe % 100 / 4) + yoe % 4 = yoe := by omega
  rw [this]
  simp only [Prod.mk.injEq, and_true]
  split <;> split at hy' <;> omega

/-! ## Instants -/

/-- The fields `epoch_ms_to_rfc3339` writes: date, hour, minute, second. -/
def fields (ms : Int) : (Int × Int × Int) × Int × Int × Int :=
  let secs := ms / 1000
  let since := secs % 86400
  (toCivil (secs / 86400), since / 3600, since % 3600 / 60, since % 60)

/-- What `rfc3339_to_epoch_ms` makes of a UTC instant's fields, to the second. -/
def instant (y m d h mi s : Int) : Int := (fromCivil y m d * 86400 + h * 3600 + mi * 60 + s) * 1000

/-- An instant written to the second is a valid date and time that reads back
as that second. -/
theorem written_reads_back (ms : Int) :
    let f := fields ms
    Valid f.1.1 f.1.2.1 f.1.2.2 ∧ 0 ≤ f.2.1 ∧ f.2.1 ≤ 23 ∧ 0 ≤ f.2.2.1 ∧ f.2.2.1 ≤ 59 ∧
      0 ≤ f.2.2.2 ∧ f.2.2.2 ≤ 59 ∧
      instant f.1.1 f.1.2.1 f.1.2.2 f.2.1 f.2.2.1 f.2.2.2 = ms / 1000 * 1000 := by
  obtain ⟨hv, hb⟩ := to_from (ms / 1000 / 86400)
  simp only [fields, instant]
  refine ⟨hv, by omega, by omega, by omega, by omega, by omega, by omega, ?_⟩
  rw [hb]; omega

/-- `2023-02-30` does not exist; read without validation, it was `2023-03-02`. -/
theorem feb_30_was_march_2 :
    ¬ Valid 2023 2 30 ∧ fromCivil 2023 2 30 = fromCivil 2023 3 2 := by
  refine ⟨fun h => ?_, by decide⟩
  have := h.2.2.2
  simp [dim, leap] at this

end Drsg.Calendar
