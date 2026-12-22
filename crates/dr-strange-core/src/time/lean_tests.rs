//! Differential tests of the calendar against `verify/Drsg/Calendar.lean`.

use super::*;
use dr_strange_lean::{Rng, agree, cases};

/// The first millisecond of year 0.
const FIRST_MS: i64 = -62_167_219_200_000;

/// The last millisecond of year 9999.
const LAST_MS: i64 = 253_402_300_799_999;

/// A signed number in `-n..n`.
fn signed(rng: &mut Rng, n: u64) -> i64 {
    i64::try_from(rng.below(2 * n)).unwrap() - i64::try_from(n).unwrap()
}

/// The date `civil_date` reads, then its day number, or `err`.
fn civil(y: i64, m: i64, d: i64) -> String {
    civil_date(&format!("{y:04}-{m:02}-{d:02}")).map_or("err".into(), |(y, m, d)| {
        days_from_civil(y, m, d).to_string()
    })
}

/// The fields of what `epoch_ms_to_rfc3339` writes, as the oracle answers them.
fn fields(ms: i64) -> String {
    let s = epoch_ms_to_rfc3339(ms);
    let n = |r: std::ops::Range<usize>| s[r].parse::<i64>().unwrap();
    format!(
        "{} {} {} {} {} {}",
        n(0..4),
        n(5..7),
        n(8..10),
        n(11..13),
        n(14..16),
        n(17..19)
    )
}

#[test]
fn a_date_and_its_day_number_agree_with_the_lean_model() {
    let mut rng = Rng::seeded(0xca1e_da75);
    let mut requests = Vec::new();
    let mut rust = Vec::new();
    for _ in 0..cases(20_000) {
        let y = i64::try_from(rng.below(10_000)).unwrap();
        let (m, d) = (
            i64::try_from(rng.below(14)).unwrap(),
            i64::try_from(rng.below(33)).unwrap(),
        );
        requests.push(format!("civil {y} {m} {d}"));
        rust.push(civil(y, m, d));
        let span = if rng.below(2) == 0 {
            4_000_000
        } else {
            1 << 40
        };
        let n = signed(&mut rng, span);
        requests.push(format!("days {n}"));
        let (y, m, d) = civil_from_days(n);
        rust.push(format!("{y} {m} {d}"));
        // Years 0 through 9999: what `{year:04}` writes and `civil_date` reads.
        let ms = FIRST_MS
            + i64::try_from(rng.below(u64::try_from(LAST_MS - FIRST_MS + 1).unwrap())).unwrap();
        requests.push(format!("instant {ms}"));
        rust.push(fields(ms));
        assert_eq!(
            rfc3339_to_epoch_ms(&epoch_ms_to_rfc3339(ms)),
            Some(ms.div_euclid(1000) * 1000),
            "{ms} does not read back"
        );
    }
    agree(&requests, &rust);
}
