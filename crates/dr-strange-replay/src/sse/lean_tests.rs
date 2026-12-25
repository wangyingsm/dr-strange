//! `events` against the Lean model of an event stream (`verify/Drsg/Sse.lean`):
//! random streams mixing CRLF, LF and bare CR endings, cut anywhere, and the
//! same events from each.

use super::*;
use dr_strange_lean::{Rng, agree, cases, hex};

/// What a stream is put together from: endings, fields, near-fields, and text
/// `trim` and the space after `data:` treat specially.
const PARTS: [&str; 24] = [
    "\r",
    "\n",
    "\r\n",
    "\r\r",
    "\n\n",
    "\r\n\r\n",
    "data:",
    "data: ",
    "data:  ",
    "data",
    " data:",
    "event:",
    "event: ",
    "event",
    ":",
    "id: 1",
    "retry: 5",
    "x",
    "{\"a\":1}",
    " ",
    "\t",
    "\u{85}",
    "\u{3000}é",
    "\u{feff}",
];

/// The events as the oracle writes them: each its name, `-` for none, and its
/// data, the text in hex after a letter.
fn text(events: &[Event]) -> String {
    if events.is_empty() {
        return "-".into();
    }
    let one = |e: &Event| {
        let name = e.name.as_ref().map(|n| format!("n{}", hex(n.as_bytes())));
        format!(
            "{}:{}",
            name.unwrap_or_else(|| "-".into()),
            hex(e.data.as_bytes())
        )
    };
    events.iter().map(one).collect::<Vec<_>>().join(" ")
}

#[test]
fn with_the_lean_model() {
    let mut rng = Rng::seeded(0x0073_7365);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        let stream: String = (0..rng.below(16))
            .map(|_| PARTS[rng.below(PARTS.len() as u64) as usize])
            .collect();
        requests.push(format!("sse {}", hex(stream.as_bytes())));
        rust.push(text(&events(&stream)));
    }
    agree(&requests, &rust);
}
