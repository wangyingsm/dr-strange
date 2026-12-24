//! `names_tool` against the Lean model of it (`verify/Drsg/Tools.lean`): names
//! put together from a server, a tool and separators, and the same verdict on
//! each.

use super::*;
use dr_strange_lean::{Rng, agree, cases, hex};

/// Random text of up to `max` characters, few enough that a server repeats
/// and overlaps itself.
fn word(rng: &mut Rng, max: u64) -> String {
    const CHARS: [char; 9] = ['a', 'a', 'b', '_', '_', '-', '.', '/', 'é'];
    (0..rng.below(max + 1))
        .map(|_| CHARS[rng.below(CHARS.len() as u64) as usize])
        .collect()
}

#[test]
fn with_the_lean_model() {
    let mut rng = Rng::seeded(0x746f_6f6c);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    let args = json!({});
    for _ in 0..cases(20_000) {
        let (server, tool) = (word(&mut rng, 4), word(&mut rng, 3));
        let mut name = String::new();
        for _ in 0..rng.below(5) {
            match rng.below(3) {
                0 => name.push_str(&server),
                1 => name.push('_'),
                _ => name.push_str(&word(&mut rng, 3)),
            }
        }
        if rng.below(8) > 0 {
            name.push_str(&tool);
        }
        let call = ToolCall {
            server: &server,
            tool: &tool,
            args: &args,
        };
        let request = [&server, &tool, &name].map(|s| hex(s.as_bytes())).join(" ");
        requests.push(format!("tool {request}"));
        rust.push(if names_tool(&name, call) { "ok" } else { "err" }.to_string());
    }
    let named = rust.iter().filter(|r| *r == "ok").count();
    assert!(
        named > requests.len() / 20,
        "too few names match to test it"
    );
    agree(&requests, &rust);
}
