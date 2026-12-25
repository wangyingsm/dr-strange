//! `Relay::bind`, `binding` and `unbind` against the Lean model of them
//! (`verify/Drsg/Binding.lean`): random answers served to random calls, and
//! the same run held to and the same runs kept out of.

use super::*;
use dr_strange_lean::{Rng, agree, cases};

/// Up to four ids, one perhaps twice.
fn ids(rng: &mut Rng) -> Vec<String> {
    (0..rng.below(5))
        .map(|_| rng.below(12).to_string())
        .collect()
}

/// Numbers as a list, `-` for none.
fn list(ns: &[String]) -> String {
    if ns.is_empty() {
        "-".into()
    } else {
        ns.join(",")
    }
}

#[test]
fn with_the_lean_model() {
    let mut rng = Rng::seeded(0x6269_6e64);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    let mut held = 0;
    for _ in 0..cases(5_000) {
        let relay = Relay::new(ReplayOptions::default()).unwrap();
        let (mut words, mut answers) = (Vec::new(), Vec::new());
        for _ in 0..rng.below(10) {
            let ids = ids(&mut rng);
            if rng.below(20) == 0 {
                relay.unbind("p");
                words.push("u".to_string());
            } else {
                let run = rng.below(5).to_string();
                relay.bind("p", &ids, &run);
                words.push(format!("b:{run}:{}", list(&ids)));
            }
            let asked = self::ids(&mut rng);
            let (own, mut avoid) = relay.binding("p", asked.iter().map(String::as_str));
            avoid.sort();
            held += usize::from(own.is_some());
            words.push(format!("q:{}", list(&asked)));
            answers.push(format!(
                "{}/{}",
                own.unwrap_or_else(|| "-".into()),
                list(&avoid)
            ));
        }
        requests.push(format!("runs {}", words.join(" ")).trim_end().to_string());
        rust.push(answers.join(" "));
    }
    assert!(
        held > requests.len() / 4,
        "too few calls are held to test it"
    );
    agree(&requests, &rust);
}
