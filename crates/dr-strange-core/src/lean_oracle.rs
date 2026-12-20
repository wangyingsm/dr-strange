//! The Lean oracle built in `verify/`, for the differential tests that tie each
//! proved model to the code it describes.
//!
//! `DRSG_LEAN_ORACLE` names the built `drsg-oracle`; without it a test says so
//! and passes, so a plain `cargo test` needs no Lean. `DRSG_LEAN_CASES` sets
//! the number of random cases and `DRSG_LEAN_SEED` replays a run.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

/// SplitMix64: a dependency-free generator whose runs replay from a seed.
pub(crate) struct Rng(u64);

impl Rng {
    /// The generator for one test, seeded from `DRSG_LEAN_SEED` or `seed`.
    pub(crate) fn seeded(seed: u64) -> Self {
        Self(std::env::var("DRSG_LEAN_SEED").map_or(seed, |v| v.parse().expect("DRSG_LEAN_SEED")))
    }

    /// The next 64 random bits.
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number below `n`.
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// How many random cases to run: `DRSG_LEAN_CASES`, or `default`.
pub(crate) fn cases(default: usize) -> usize {
    std::env::var("DRSG_LEAN_CASES").map_or(default, |v| v.parse().expect("DRSG_LEAN_CASES"))
}

/// Bytes as lowercase hex, `-` for none: the oracle's byte-string form.
pub(crate) fn hex(bs: &[u8]) -> String {
    if bs.is_empty() {
        return "-".into();
    }
    bs.iter().map(|b| format!("{b:02x}")).collect()
}

/// The oracle's answer to each request, in order, or `None` when no oracle is
/// configured.
pub(crate) fn ask(requests: &[String]) -> Option<Vec<String>> {
    let Ok(oracle) = std::env::var("DRSG_LEAN_ORACLE") else {
        eprintln!("DRSG_LEAN_ORACLE is not set: skipped (`just gate-verify` runs it)");
        return None;
    };
    let mut child = Command::new(&oracle)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("running {oracle}: {e}"));
    let mut stdin = child.stdin.take().unwrap();
    let input: String = requests.iter().map(|r| format!("{r}\n")).collect();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let answers: Vec<String> = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|l| l.unwrap())
        .collect();
    writer.join().unwrap().unwrap();
    assert!(child.wait().unwrap().success(), "the oracle failed");
    assert_eq!(
        answers.len(),
        requests.len(),
        "the oracle answered a different number of requests"
    );
    Some(answers)
}

/// Fail on the first request whose `rust` answer differs from the oracle's.
pub(crate) fn agree(requests: &[String], rust: &[String]) {
    let Some(lean) = ask(requests) else { return };
    for ((req, r), l) in requests.iter().zip(rust).zip(&lean) {
        assert_eq!(r, l, "Rust and the Lean model disagree on `{req}`");
    }
    eprintln!("{} requests agreed with the Lean model", requests.len());
}
