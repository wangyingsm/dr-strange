//! `hunks` against the Lean model of a unified diff (`verify/Drsg/Hunks.lean`):
//! random diffs whose content lines read like `+++` and `@@` headers, and the
//! same new-side ranges under the same files.

use super::*;
use dr_strange_lean::{Rng, agree, cases};

/// Text a content line may carry: headers among it.
const TEXTS: [&str; 7] = [
    "x",
    "",
    "++ b/evil.rs",
    "++ /dev/null",
    "@@ -1 +1 @@",
    "@ -9,9 +9,9 @@ fn f()",
    "-- a/x",
];

/// One random hunk: its lines and its oracle word.
fn hunk(rng: &mut Rng) -> (Vec<String>, String) {
    let (mut body, mut old, mut new) = (Vec::new(), 0, 0);
    for _ in 0..rng.below(6) {
        let t = TEXTS[rng.below(TEXTS.len() as u64) as usize];
        body.push(match rng.below(6) {
            0 => {
                (old, new) = (old + 1, new + 1);
                format!(" {t}")
            }
            1 => {
                old += 1;
                format!("-{t}")
            }
            2 | 3 => {
                new += 1;
                format!("+{t}")
            }
            4 => {
                (old, new) = (old + 1, new + 1);
                String::new()
            }
            _ => "\\ No newline at end of file".into(),
        });
    }
    let (os, ns) = (rng.below(40), rng.below(40));
    // A side of length one may be written without it, as git does.
    let side = |sign: char, start: u64, len: u64| match len {
        1 if start.is_multiple_of(2) => format!("{sign}{start}"),
        _ => format!("{sign}{start},{len}"),
    };
    let tail = if rng.below(2) == 0 {
        " fn f(a: -1, b: +2)"
    } else {
        ""
    };
    let mut lines = vec![format!(
        "@@ {} {} @@{tail}",
        side('-', os, old),
        side('+', ns, new)
    )];
    lines.extend(body);
    (lines, format!("h:{ns}:{new}"))
}

#[test]
fn with_the_lean_model() {
    let mut rng = Rng::seeded(0x6875_6e6b);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(10_000) {
        let (mut diff, mut words) = (Vec::new(), Vec::new());
        for i in 0..rng.below(4) {
            let path = format!("src/f{i}.rs");
            let deleted = rng.below(5) == 0;
            diff.push(format!("diff --git a/{path} b/{path}"));
            if deleted {
                diff.extend(["deleted file mode 100644".into(), format!("--- a/{path}")]);
                diff.push("+++ /dev/null".into());
                words.push("d".to_string());
            } else {
                diff.extend([
                    "index 1111111..2222222 100644".into(),
                    format!("--- a/{path}"),
                ]);
                diff.push(format!("+++ b/{path}"));
                words.push(format!("f:{path}"));
            }
            for _ in 0..rng.below(4) {
                let (lines, word) = hunk(&mut rng);
                diff.extend(lines);
                words.push(word);
            }
        }
        requests.push(format!("hunks {}", words.join(" ")).trim_end().to_string());
        let got: Vec<String> = hunks(&diff.join("\n"))
            .into_iter()
            .map(|(file, rs)| {
                let rs: Vec<String> = rs.iter().map(|(s, e)| format!("{s}-{e}")).collect();
                format!("{file}:{}", rs.join(","))
            })
            .collect();
        rust.push(if got.is_empty() {
            "-".into()
        } else {
            got.join(" ")
        });
    }
    agree(&requests, &rust);
}
