//! Replay keys against the Lean model of what they hash
//! (`verify/Drsg/Canon.lean`): the model writes the bytes of a random message,
//! and the key must be their digest; and call ids are numbered as it numbers
//! them. Sorted JSON against its own model (`verify/Drsg/Json.lean`).

use super::*;
use dr_strange_lean::{Rng, agree, ask, cases, hex};
use serde_json::json;

/// Random text of up to `max` characters, tags and length bytes among them.
fn word(rng: &mut Rng, max: u64) -> String {
    const CHARS: [char; 10] = ['a', 'T', 'U', 'R', 'M', 'O', '\0', '\u{1}', '\u{8}', 'é'];
    (0..rng.below(max + 1))
        .map(|_| CHARS[rng.below(CHARS.len() as u64) as usize])
        .collect()
}

/// A random media part, and the kind and value the model keys it by.
fn media(rng: &mut Rng) -> (Media, String) {
    let kind = ["image", "audio"][rng.below(2) as usize];
    let part = json!({"data": word(rng, 3), "mimeType": "image/png"});
    let read = Media::of(kind, &part).expect("a media part");
    let fields = format!(
        "{}:{}",
        hex(kind.as_bytes()),
        hex(sorted_json(&part).as_bytes())
    );
    (read, fields)
}

/// A random block, and the word a request names it by.
fn block(rng: &mut Rng) -> (Block, String) {
    let h = |s: &str| hex(s.as_bytes());
    let call = CallId(format!("c{}", rng.below(12)));
    let id = h(&call.0);
    match rng.below(5) {
        0 => {
            let text = word(rng, 5);
            let request = format!("t:{}", h(&text));
            (Block::Text(text), request)
        }
        1 => {
            let (name, input) = (word(rng, 3), word(rng, 4));
            let request = format!("u:{id}:{}:{}", h(&name), h(&input));
            (Block::ToolUse { call, name, input }, request)
        }
        2 => {
            let (error, content) = (rng.below(2) == 1, word(rng, 4));
            let mut request = format!("r:{id}:{}:{}", u8::from(error), h(&content));
            let mut carried = Vec::new();
            for _ in 0..rng.below(4) {
                let (read, fields) = media(rng);
                request.push_str(&format!(":{fields}"));
                carried.push(read);
            }
            let result = Block::ToolResult {
                call,
                error,
                content,
                media: carried,
            };
            (result, request)
        }
        3 => {
            let (read, fields) = media(rng);
            (Block::Media(read), format!("p:{fields}"))
        }
        _ => {
            let (kind, value) = (word(rng, 3), word(rng, 4));
            let request = format!("p:{}:{}", h(&kind), h(&value));
            (Block::Other { kind, value }, request)
        }
    }
}

/// The digest a key keeps of bytes given as hex.
fn digest(bytes: &str) -> String {
    let bytes: Vec<u8> = (0..bytes.len() / 2)
        .map(|i| u8::from_str_radix(&bytes[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let full = Sha256::digest(&bytes);
    full[..KEY_BYTES]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn keys_with_the_lean_model() {
    const ROLES: [Role; 4] = [Role::System, Role::User, Role::Assistant, Role::Tool];
    let mut rng = Rng::seeded(0x6b65_7973);
    let (mut requests, mut keys) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        if rng.below(4) == 0 {
            let parts: Vec<String> = (0..rng.below(5)).map(|_| word(&mut rng, 5)).collect();
            let words: String = parts
                .iter()
                .map(|p| format!(" {}", hex(p.as_bytes())))
                .collect();
            requests.push(format!("keyof{words}"));
            let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
            keys.push(("env", NodeKey::of("env", &parts)));
        } else {
            let parent = NodeKey::named("env", &word(&mut rng, 5));
            let role = ROLES[rng.below(4) as usize];
            let mut request = format!("key {} {}", hex(parent.0.as_bytes()), role.as_str());
            let mut blocks = Vec::new();
            for _ in 0..rng.below(5) {
                let (block, word) = block(&mut rng);
                request.push_str(&format!(" {word}"));
                blocks.push(block);
            }
            requests.push(request);
            keys.push(("msg", NodeKey::child(&parent, &Message { role, blocks })));
        }
    }
    let Some(hashed) = ask(&requests) else { return };
    for ((request, (kind, key)), bytes) in requests.iter().zip(&keys).zip(&hashed) {
        assert_eq!(
            key.as_str(),
            format!("{kind}:{}", digest(bytes)),
            "Rust and the Lean model disagree on `{request}`, which hashes {bytes}"
        );
    }
    eprintln!("{} keys agreed with the Lean model", requests.len());
}

#[test]
fn call_ids_with_the_lean_model() {
    let mut rng = Rng::seeded(0x6361_6c6c);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(5_000) {
        let mut ids = CallIds::default();
        let (mut request, mut numbers) = (String::from("positions"), Vec::new());
        for _ in 0..rng.below(20) {
            let raw = format!("call_{}", rng.below(14));
            request.push_str(&format!(" {raw}"));
            let at = ids.position(&raw);
            numbers.push(at.as_str().strip_prefix('c').expect("c<n>").to_string());
        }
        requests.push(request);
        rust.push(numbers.join(" "));
    }
    agree(&requests, &rust);
}

/// Random text among the characters JSON escapes and those around them.
fn string(rng: &mut Rng) -> String {
    (0..rng.below(5))
        .map(|_| match rng.below(4) {
            0 => char::from(rng.below(0x22) as u8),
            1 => ['"', '\\', '/', '\u{7f}', ',', ':', '}', ']'][rng.below(8) as usize],
            2 => ['é', '\u{2028}', '\u{ffff}', '😀'][rng.below(4) as usize],
            _ => ['a', 'b'][rng.below(2) as usize],
        })
        .collect()
}

/// A random number of each kind JSON holds.
fn number(rng: &mut Rng) -> Value {
    match rng.below(4) {
        0 => json!(rng.bits()),
        1 => json!(rng.bits() as i64),
        2 => json!(rng.below(3) as f64 - 1.0),
        _ => json!(Some(f64::from_bits(rng.bits())).filter(|f| f.is_finite())),
    }
}

/// A random value, its words added to `request` with each object's pairs in
/// the order they were made.
fn value(rng: &mut Rng, depth: u64, request: &mut String) -> Value {
    let h = |s: &str| hex(s.as_bytes());
    match rng.below(if depth == 0 { 4 } else { 7 }) {
        0 => {
            request.push_str(" z");
            Value::Null
        }
        1 => {
            let b = rng.below(2) == 1;
            request.push_str(if b { " y" } else { " n" });
            Value::Bool(b)
        }
        2 => {
            let n = number(rng);
            if n.is_null() {
                request.push_str(" z");
            } else {
                request.push_str(&format!(" # {}", h(&n.to_string())));
            }
            n
        }
        3 => {
            let s = string(rng);
            request.push_str(&format!(" s {}", h(&s)));
            Value::String(s)
        }
        4 => {
            request.push_str(" [");
            let items = (0..rng.below(4))
                .map(|_| value(rng, depth - 1, request))
                .collect();
            request.push_str(" ]");
            Value::Array(items)
        }
        _ => {
            request.push_str(" {");
            let mut map = serde_json::Map::new();
            for _ in 0..rng.below(6) {
                let key = string(rng);
                if map.contains_key(&key) {
                    continue;
                }
                request.push_str(&format!(" {}", h(&key)));
                let held = value(rng, depth - 1, request);
                map.insert(key, held);
            }
            request.push_str(" }");
            Value::Object(map)
        }
    }
}

#[test]
fn sorted_json_with_the_lean_model() {
    let mut rng = Rng::seeded(0x6a73_6f6e);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        let mut request = String::from("json");
        let value = value(&mut rng, 3, &mut request);
        requests.push(request);
        rust.push(hex(sorted_json(&value).as_bytes()));
    }
    agree(&requests, &rust);
}
