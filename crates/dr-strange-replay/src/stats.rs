//! The statistics `compare` reports, written here rather than depended on
//! (ROADMAP §19): an exact test for pass rates, a bootstrap interval for the
//! rest, and how many runs a difference would take to decide.

/// The significance level every test here decides at.
pub const ALPHA: f64 = 0.05;
/// Resamples a bootstrap interval draws.
pub const RESAMPLES: usize = 2000;
/// The power a runs-needed estimate is for.
pub const POWER: f64 = 0.8;
/// Runs a side needs before a bootstrap interval is drawn: a side of one
/// resamples to itself, and an interval from a handful claims a certainty it lacks.
pub const MIN_BOOTSTRAP: usize = 5;

/// The standard normal quantile at `1 - ALPHA / 2`.
const Z_ALPHA: f64 = 1.959_963_984_540_054;
/// The standard normal quantile at `POWER`.
const Z_POWER: f64 = 0.841_621_233_572_914_3;

/// How many of a side's runs passed a check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Tally {
    /// Runs that passed.
    pub passed: u64,
    /// Runs judged.
    pub runs: u64,
}

impl Tally {
    /// The share that passed; `None` with no runs.
    pub fn rate(self) -> Option<f64> {
        (self.runs > 0).then_some(self.passed as f64 / self.runs as f64)
    }
}

/// Fisher's exact test, two-sided: the chance of a split of passes between the
/// two sides at least as uneven as this one, if both pass at one rate.
pub fn fisher_exact(a: Tally, b: Tally) -> f64 {
    let total = a.runs + b.runs;
    let passed = a.passed + b.passed;
    if total == 0 {
        return 1.0;
    }
    let ln_fact = ln_factorials(total);
    let ln_choose =
        |n: u64, k: u64| ln_fact[n as usize] - ln_fact[k as usize] - ln_fact[(n - k) as usize];
    let ln_all = ln_choose(total, a.runs);
    let p = |x: u64| (ln_choose(passed, x) + ln_choose(total - passed, a.runs - x) - ln_all).exp();
    let observed = p(a.passed);
    let low = (a.runs + passed).saturating_sub(total);
    let high = a.runs.min(passed);
    // R's tolerance, so tables as likely as the observed one are not lost to rounding.
    let bound = observed * (1.0 + 1e-7);
    (low..=high)
        .map(p)
        .filter(|&q| q <= bound)
        .sum::<f64>()
        .min(1.0)
}

/// `ln(k!)` for every `k` up to `n`.
fn ln_factorials(n: u64) -> Vec<f64> {
    let mut out = Vec::with_capacity(n as usize + 1);
    out.push(0.0);
    for k in 1..=n {
        out.push(out[k as usize - 1] + (k as f64).ln());
    }
    out
}

/// A two-sided `1 - ALPHA` interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    /// Its lower end.
    pub low: f64,
    /// Its upper end.
    pub high: f64,
}

impl Interval {
    /// Whether it leaves out zero, so the difference it bounds is decided.
    pub fn excludes_zero(self) -> bool {
        self.low > 0.0 || self.high < 0.0
    }
}

/// The mean of `values`; `None` when there are none.
pub fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// A percentile bootstrap interval for `mean(b) - mean(a)`, resampling each
/// side on its own; `None` when either side has fewer than [`MIN_BOOTSTRAP`]
/// runs. The same `seed` draws the same interval.
pub fn bootstrap_mean_diff(a: &[f64], b: &[f64], seed: u64) -> Option<Interval> {
    if a.len() < MIN_BOOTSTRAP || b.len() < MIN_BOOTSTRAP {
        return None;
    }
    let mut rng = SplitMix64(seed);
    let mut resample = |side: &[f64]| {
        (0..side.len())
            .map(|_| side[rng.below(side.len())])
            .sum::<f64>()
            / side.len() as f64
    };
    let mut diffs: Vec<f64> = (0..RESAMPLES)
        .map(|_| {
            let ma = resample(a);
            resample(b) - ma
        })
        .collect();
    diffs.sort_by(f64::total_cmp);
    let at = |q: f64| diffs[((q * (RESAMPLES - 1) as f64).round() as usize).min(RESAMPLES - 1)];
    Some(Interval {
        low: at(ALPHA / 2.0),
        high: at(1.0 - ALPHA / 2.0),
    })
}

/// About how many runs each side needs for a two-proportion test to tell
/// these pass rates apart at `ALPHA` with `POWER`; `None` when they are equal.
pub fn runs_needed(p1: f64, p2: f64) -> Option<u64> {
    let diff = (p1 - p2).abs();
    if diff < f64::EPSILON {
        return None;
    }
    let pooled = (p1 + p2) / 2.0;
    let root = Z_ALPHA * (2.0 * pooled * (1.0 - pooled)).sqrt()
        + Z_POWER * (p1 * (1.0 - p1) + p2 * (1.0 - p2)).sqrt();
    Some((root * root / (diff * diff)).ceil() as u64)
}

/// A small seeded generator, so a bootstrap is reproducible run to run.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n`, by multiply-shift.
    fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next()) * n as u128) >> 64) as usize
    }
}

#[cfg(test)]
mod tests {
    use statrs::distribution::{ContinuousCDF, Discrete, Hypergeometric, Normal};

    use super::*;

    fn tally(passed: u64, runs: u64) -> Tally {
        Tally { passed, runs }
    }

    /// Fisher's two-sided p from statrs's hypergeometric distribution.
    fn reference(a: Tally, b: Tally) -> f64 {
        let total = a.runs + b.runs;
        let passed = a.passed + b.passed;
        let dist = Hypergeometric::new(total, passed, a.runs).unwrap();
        let observed = dist.pmf(a.passed);
        let low = (a.runs + passed).saturating_sub(total);
        (low..=a.runs.min(passed))
            .map(|x| dist.pmf(x))
            .filter(|&q| q <= observed * (1.0 + 1e-7))
            .sum::<f64>()
            .min(1.0)
    }

    #[test]
    fn fisher_matches_published_values() {
        // The tea-tasting table: 3 of 4 against 1 of 4.
        assert!((fisher_exact(tally(3, 4), tally(1, 4)) - 0.485_714).abs() < 1e-6);
        // The POC's 7 of 10 against 2 of 5, which looked like a regression.
        let p = fisher_exact(tally(7, 10), tally(2, 5));
        assert!((p - 0.328_671).abs() < 1e-6, "{p}");
        assert!((fisher_exact(tally(10, 10), tally(0, 10)) - 1.082_509e-5).abs() < 1e-10);
    }

    #[test]
    fn fisher_matches_a_reference_implementation_on_every_small_table() {
        for runs_a in 1..=12 {
            for runs_b in 1..=12 {
                for passed_a in 0..=runs_a {
                    for passed_b in 0..=runs_b {
                        let (a, b) = (tally(passed_a, runs_a), tally(passed_b, runs_b));
                        let (ours, theirs) = (fisher_exact(a, b), reference(a, b));
                        assert!((ours - theirs).abs() < 1e-9, "{a:?} {b:?}: {ours} {theirs}");
                    }
                }
            }
        }
    }

    #[test]
    fn fisher_is_symmetric_and_one_where_nothing_differs() {
        assert_eq!(fisher_exact(tally(0, 0), tally(0, 0)), 1.0);
        assert!((fisher_exact(tally(5, 10), tally(5, 10)) - 1.0).abs() < 1e-12);
        let (a, b) = (tally(7, 10), tally(2, 5));
        assert!((fisher_exact(a, b) - fisher_exact(b, a)).abs() < 1e-12);
    }

    #[test]
    fn the_normal_quantiles_are_what_statrs_computes() {
        let normal = Normal::standard();
        assert!((normal.inverse_cdf(1.0 - ALPHA / 2.0) - Z_ALPHA).abs() < 1e-9);
        assert!((normal.inverse_cdf(POWER) - Z_POWER).abs() < 1e-9);
    }

    #[test]
    fn runs_needed_matches_the_textbook_and_grows_as_the_gap_shrinks() {
        // 50% against 70%, alpha 0.05 two-sided, power 0.8: 93 per group.
        assert_eq!(runs_needed(0.5, 0.7), Some(93));
        assert_eq!(runs_needed(0.7, 0.5), Some(93));
        assert!(runs_needed(0.5, 0.6).unwrap() > runs_needed(0.5, 0.7).unwrap());
        assert_eq!(runs_needed(0.4, 0.4), None);
    }

    #[test]
    fn a_bootstrap_interval_is_reproducible_and_decides_only_a_real_gap() {
        let a: Vec<f64> = (0..30).map(|i| 100.0 + (i % 7) as f64).collect();
        let shifted: Vec<f64> = a.iter().map(|v| v + 50.0).collect();
        let same = bootstrap_mean_diff(&a, &a, 7).unwrap();
        assert_eq!(Some(same), bootstrap_mean_diff(&a, &a, 7));
        assert!(!same.excludes_zero(), "{same:?}");
        let gap = bootstrap_mean_diff(&a, &shifted, 7).unwrap();
        assert!(
            gap.excludes_zero() && gap.low <= 50.0 && 50.0 <= gap.high,
            "{gap:?}"
        );
        assert_eq!(bootstrap_mean_diff(&[], &a, 7), None);
        assert_eq!(bootstrap_mean_diff(&a[..MIN_BOOTSTRAP - 1], &a, 7), None);
        assert!(bootstrap_mean_diff(&a[..MIN_BOOTSTRAP], &a, 7).is_some());
    }

    #[test]
    fn the_generator_stays_below_its_bound_and_reaches_each_value() {
        let mut rng = SplitMix64(1);
        let mut seen = [0_u32; 5];
        for _ in 0..5000 {
            seen[rng.below(5)] += 1;
        }
        assert!(seen.iter().all(|&n| n > 800), "{seen:?}");
    }

    #[test]
    fn a_tallys_rate_and_a_mean_are_none_when_empty() {
        assert_eq!(tally(0, 0).rate(), None);
        assert_eq!(tally(3, 4).rate(), Some(0.75));
        assert_eq!(mean(&[]), None);
        assert_eq!(mean(&[1.0, 2.0]), Some(1.5));
    }
}
