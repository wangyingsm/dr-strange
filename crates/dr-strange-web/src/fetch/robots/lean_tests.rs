//! `matches` and `Robots::allows` against the Lean model of pattern matching
//! and the longest-match rule (`verify/Drsg/Robots.lean`): the same patterns,
//! paths and rule sets, and the same verdicts.

use super::*;
use dr_strange_lean::{Rng, agree, cases};

/// Random text over the characters that carry meaning, and two that do not.
fn text(rng: &mut Rng, alphabet: &[char], max: u64) -> String {
    (0..rng.below(max + 1))
        .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
        .collect()
}

/// A path: `/` and then anything, `*` and `$` included as plain characters.
fn path(rng: &mut Rng) -> String {
    format!("/{}", text(rng, &['a', 'b', '/', 'a', 'b', '*', '$'], 6))
}

/// A pattern, never empty, so `Disallow:` keeps it.
fn pattern(rng: &mut Rng) -> String {
    let p = text(rng, &['a', 'b', '/', '*', '$'], 6);
    if p.is_empty() { "/".into() } else { p }
}

fn verdict(b: bool) -> String {
    if b { "ok" } else { "err" }.into()
}

#[test]
fn with_the_lean_model() {
    let mut rng = Rng::seeded(0x726f_626f);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        let (pat, p) = (pattern(&mut rng), path(&mut rng));
        requests.push(format!("rmatch {pat} {p}"));
        rust.push(verdict(matches(&pat, &p)));
    }
    for _ in 0..cases(5_000) {
        let p = path(&mut rng);
        let (mut file, mut words) = (String::from("User-agent: *\n"), Vec::new());
        for _ in 0..rng.below(5) {
            let (allow, pat) = (rng.below(2) == 0, pattern(&mut rng));
            file.push_str(&format!(
                "{}: {pat}\n",
                if allow { "Allow" } else { "Disallow" }
            ));
            words.push(format!("{}{pat}", if allow { '+' } else { '-' }));
        }
        requests.push(
            format!("rallow {p} {}", words.join(" "))
                .trim_end()
                .to_string(),
        );
        rust.push(verdict(Robots::parse(&file, "drsg-fetch/1.0").allows(&p)));
    }
    agree(&requests, &rust);
}
