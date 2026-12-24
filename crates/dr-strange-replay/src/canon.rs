//! The canonical form of a message, and the content key derived from it.
//!
//! Canonical means stripped of what differs between runs without the model
//! seeing a different conversation: a tool call's id becomes its position in
//! the conversation, and a tool's JSON input is written with sorted keys. What
//! a particular wire format adds on top of that is its reader's job.
//!
//! The key is a hash over an explicit, length-prefixed encoding rather than
//! over `serde_json` output, whose map order depends on a cargo feature any
//! crate in the build may switch on.

use ahash::AHashMap;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::media::Media;

/// Bytes of the SHA-256 digest a key keeps: 96 bits, written as 24 hex digits.
const KEY_BYTES: usize = 12;

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Instructions from the harness.
    System,
    /// The user, or the harness speaking as the user.
    User,
    /// The model.
    Assistant,
    /// A tool's answer, in formats that give it a role of its own.
    Tool,
}

impl Role {
    /// The role's name, as wire formats spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

/// A tool call's id, replaced by its position in the conversation (`c0`, `c1`, …).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CallId(String);

impl CallId {
    /// The positional id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The prefix of an id made up for a call the wire gave none, which tells no conversation apart.
pub const MADE_UP_ID: &str = "drsg-made-up-";

/// The positional ids one conversation has handed out, by the id the wire carried.
#[derive(Debug, Default, Clone)]
pub struct CallIds(AHashMap<String, CallId>);

impl CallIds {
    /// The positional id for `raw`, handing out the next one on first sight.
    pub fn position(&mut self, raw: &str) -> CallId {
        let next = self.0.len();
        self.0
            .entry(raw.to_string())
            .or_insert_with(|| CallId(format!("c{next}")))
            .clone()
    }

    /// The ids the wire carried, in no particular order; none made up.
    pub fn raw(&self) -> impl Iterator<Item = &str> {
        self.0
            .keys()
            .map(String::as_str)
            .filter(|id| !id.starts_with(MADE_UP_ID))
    }

    /// How many distinct ids have been seen.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no id has been seen.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One part of a message's content, in canonical form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Plain text, trimmed.
    Text(String),
    /// A call the model made: positional id, tool name, input as sorted JSON.
    ToolUse {
        /// The call's positional id.
        call: CallId,
        /// The tool called.
        name: String,
        /// The input, as [`sorted_json`].
        input: String,
    },
    /// A tool's answer to a call.
    ToolResult {
        /// The positional id of the call answered.
        call: CallId,
        /// Whether the tool reported a failure.
        error: bool,
        /// The answer's text.
        content: String,
        /// The pictures, sounds and files the answer carries, in order.
        media: Vec<Media>,
    },
    /// A picture, sound, video or file.
    Media(Media),
    /// A part no reader models, kept as its kind and its value as sorted JSON.
    Other {
        /// The part's type, as the wire names it.
        kind: String,
        /// The part, as [`sorted_json`].
        value: String,
    },
}

impl Block {
    /// A text part, trimmed.
    pub fn text(text: &str) -> Self {
        Block::Text(text.trim().to_string())
    }

    /// A tool call, its wire id made positional.
    pub fn tool_use(ids: &mut CallIds, raw_id: &str, name: &str, input: &Value) -> Self {
        Block::ToolUse {
            call: ids.position(raw_id),
            name: name.to_string(),
            input: sorted_json(input),
        }
    }

    /// A tool's answer, the call it answers made positional.
    pub fn tool_result(ids: &mut CallIds, raw_id: &str, error: bool, content: &str) -> Self {
        Block::ToolResult {
            call: ids.position(raw_id),
            error,
            content: content.trim().to_string(),
            media: Vec::new(),
        }
    }

    /// The tool result `self` is, carrying `media` beside its text.
    #[must_use]
    pub fn carrying(mut self, more: Vec<Media>) -> Self {
        if let Block::ToolResult { media, .. } = &mut self {
            media.extend(more);
        }
        self
    }

    /// A part no reader models, or the media part it turns out to be.
    pub fn other(kind: &str, value: &Value) -> Self {
        match Media::of(kind, value) {
            Some(media) => Block::Media(media),
            None => Block::Other {
                kind: kind.to_string(),
                value: sorted_json(value),
            },
        }
    }

    fn to_json(&self) -> Value {
        let parsed = |s: &str| serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.into()));
        match self {
            Block::Text(text) => serde_json::json!({"type": "text", "text": text}),
            Block::ToolUse { call, name, input } => serde_json::json!({
                "type": "tool_use", "call": call.0, "name": name, "input": parsed(input),
            }),
            Block::ToolResult {
                call,
                error,
                content,
                media,
            } => {
                let mut out = serde_json::json!({
                    "type": "tool_result", "call": call.0, "error": error, "content": content,
                });
                if !media.is_empty() {
                    out["media"] = media.iter().map(Media::to_json).collect();
                }
                out
            }
            Block::Media(media) => media.to_json(),
            Block::Other { kind, value } => {
                serde_json::json!({"type": "other", "kind": kind, "value": parsed(value)})
            }
        }
    }

    fn encode(&self, enc: &mut Encoder) {
        match self {
            Block::Text(text) => {
                enc.tag(b'T');
                enc.field(text.as_bytes());
            }
            Block::ToolUse { call, name, input } => {
                enc.tag(b'U');
                enc.field(call.0.as_bytes());
                enc.field(name.as_bytes());
                enc.field(input.as_bytes());
            }
            Block::ToolResult {
                call,
                error,
                content,
                media,
            } => {
                enc.tag(b'R');
                enc.field(call.0.as_bytes());
                enc.tag(u8::from(*error));
                enc.field(content.as_bytes());
                if !media.is_empty() {
                    enc.tag(b'M');
                    enc.count(media.len());
                    for m in media {
                        let (kind, value) = m.wire();
                        enc.field(kind.as_bytes());
                        enc.field(value.as_bytes());
                    }
                }
            }
            Block::Media(media) => {
                let (kind, value) = media.wire();
                enc.tag(b'O');
                enc.field(kind.as_bytes());
                enc.field(value.as_bytes());
            }
            Block::Other { kind, value } => {
                enc.tag(b'O');
                enc.field(kind.as_bytes());
                enc.field(value.as_bytes());
            }
        }
    }
}

/// A message in canonical form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Who wrote it.
    pub role: Role,
    /// Its content, in order.
    pub blocks: Vec<Block>,
}

impl Message {
    /// Its blocks as a JSON array, the form a `_runs` plane stores.
    pub fn content(&self) -> String {
        let blocks: Vec<Value> = self.blocks.iter().map(Block::to_json).collect();
        sorted_json(&Value::Array(blocks))
    }

    fn encode(&self, enc: &mut Encoder) {
        enc.field(self.role.as_str().as_bytes());
        enc.count(self.blocks.len());
        for block in &self.blocks {
            block.encode(enc);
        }
    }
}

/// A node's key in a `_runs` plane.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeKey(String);

impl NodeKey {
    /// The key of a node that is not a message (a task, an environment),
    /// from its kind and the parts that identify it.
    pub fn of(kind: &str, parts: &[&str]) -> Self {
        let mut enc = Encoder::default();
        enc.count(parts.len());
        for part in parts {
            enc.field(part.as_bytes());
        }
        NodeKey(format!("{kind}:{}", enc.finish()))
    }

    /// A key that names its node rather than hashing it: `<kind>:<name>`.
    pub fn named(kind: &str, name: &str) -> Self {
        NodeKey(format!("{kind}:{name}"))
    }

    /// A key as the plane stores it.
    pub(crate) fn stored(key: String) -> Self {
        NodeKey(key)
    }

    /// The key of `msg` reached from `parent`.
    pub fn child(parent: &NodeKey, msg: &Message) -> Self {
        let mut enc = Encoder::default();
        enc.field(parent.0.as_bytes());
        msg.encode(&mut enc);
        NodeKey(format!("msg:{}", enc.finish()))
    }

    /// The key as stored.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `value` as compact JSON with every object's keys sorted.
pub fn sorted_json(value: &Value) -> String {
    let mut out = String::new();
    write_sorted(value, &mut out);
    out
}

fn write_sorted(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_sorted(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_sorted(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// A length-prefixed byte stream into SHA-256, so no two field sequences collide.
#[derive(Default)]
struct Encoder(Sha256);

impl Encoder {
    fn tag(&mut self, byte: u8) {
        self.0.update([byte]);
    }

    fn count(&mut self, n: usize) {
        self.0.update((n as u64).to_le_bytes());
    }

    fn field(&mut self, bytes: &[u8]) {
        self.count(bytes.len());
        self.0.update(bytes);
    }

    fn finish(self) -> String {
        let digest = self.0.finalize();
        digest[..KEY_BYTES]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

#[cfg(test)]
mod lean_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_media_part_keys_as_it_did_before_media_was_read() {
        let part = json!({"type": "image", "source":
            {"type": "base64", "media_type": "image/png", "data": "AAAA"}});
        let read = Message {
            role: Role::User,
            blocks: vec![Block::other("image", &part)],
        };
        assert!(
            matches!(&read.blocks[0], Block::Media(m) if m.mime.as_deref() == Some("image/png"))
        );
        let before = Message {
            role: Role::User,
            blocks: vec![Block::Other {
                kind: "image".into(),
                value: sorted_json(&part),
            }],
        };
        let root = NodeKey::named("task", "t");
        assert_eq!(NodeKey::child(&root, &read), NodeKey::child(&root, &before));
        assert!(!read.content().contains("\"value\""), "{}", read.content());
    }

    #[test]
    fn a_tool_results_media_is_part_of_its_key_and_of_what_is_stored() {
        let result = |media| Message {
            role: Role::Tool,
            blocks: vec![
                Block::tool_result(&mut CallIds::default(), "a", false, "ok").carrying(media),
            ],
        };
        let shot = Media::of("image", &json!({"data": "AAAA", "mimeType": "image/png"})).unwrap();
        let root = NodeKey::named("task", "t");
        let plain = result(Vec::new());
        assert_eq!(
            plain.content(),
            r#"[{"call":"c0","content":"ok","error":false,"type":"tool_result"}]"#
        );
        let shown = result(vec![shot]);
        assert_ne!(NodeKey::child(&root, &plain), NodeKey::child(&root, &shown));
        assert!(
            shown.content().contains(r#""media":[{"bytes":3,"#),
            "{}",
            shown.content()
        );
        assert_eq!(
            Block::text("x").carrying(Vec::new()),
            Block::text("x"),
            "only a tool result carries media"
        );
    }

    fn call(ids: &mut CallIds, raw: &str) -> Message {
        Message {
            role: Role::Assistant,
            blocks: vec![Block::tool_use(ids, raw, "read", &json!({"path": "a"}))],
        }
    }

    #[test]
    fn a_call_id_is_its_position_not_its_wire_id() {
        let root = NodeKey::of("env", &["e"]);
        let one = NodeKey::child(&root, &call(&mut CallIds::default(), "toolu_A"));
        let two = NodeKey::child(&root, &call(&mut CallIds::default(), "toolu_B"));
        assert_eq!(one, two);
    }

    #[test]
    fn a_result_names_the_position_of_the_call_it_answers() {
        let mut ids = CallIds::default();
        ids.position("first");
        let Block::ToolResult { call, .. } = Block::tool_result(&mut ids, "first", false, "ok")
        else {
            unreachable!()
        };
        assert_eq!(call.as_str(), "c0");
        assert_eq!(ids.position("second").as_str(), "c1");
    }

    #[test]
    fn the_key_order_of_a_tool_input_does_not_change_the_key() {
        let mut ids = CallIds::default();
        let a = Block::tool_use(&mut ids, "x", "f", &json!({"a": 1, "b": {"d": 2, "c": 3}}));
        let mut ids = CallIds::default();
        let b = Block::tool_use(&mut ids, "x", "f", &json!({"b": {"c": 3, "d": 2}, "a": 1}));
        assert_eq!(a, b);
    }

    #[test]
    fn the_parent_and_the_role_are_part_of_the_key() {
        let msg = Message {
            role: Role::User,
            blocks: vec![Block::text("hi")],
        };
        let a = NodeKey::of("env", &["a"]);
        let b = NodeKey::of("env", &["b"]);
        assert_ne!(NodeKey::child(&a, &msg), NodeKey::child(&b, &msg));
        let system = Message {
            role: Role::System,
            ..msg.clone()
        };
        assert_ne!(NodeKey::child(&a, &msg), NodeKey::child(&a, &system));
    }

    #[test]
    fn block_and_part_boundaries_are_part_of_the_key() {
        let root = NodeKey::of("env", &["e"]);
        let split = |a: &str, b: &str| Message {
            role: Role::User,
            blocks: vec![Block::text(a), Block::text(b)],
        };
        assert_ne!(
            NodeKey::child(&root, &split("ab", "c")),
            NodeKey::child(&root, &split("a", "bc"))
        );
        assert_ne!(
            NodeKey::of("task", &["ab", "c"]),
            NodeKey::of("task", &["a", "bc"])
        );
    }

    #[test]
    fn text_is_trimmed_and_the_key_names_its_kind() {
        assert_eq!(Block::text("  hi \n"), Block::text("hi"));
        let key = NodeKey::of("task", &["t"]);
        assert!(key.as_str().starts_with("task:"));
        assert_eq!(key.as_str().len(), "task:".len() + 2 * KEY_BYTES);
    }

    #[test]
    fn sorted_json_sorts_nested_objects_and_keeps_array_order() {
        let v = json!({"b": [3, {"z": 1, "y": "q\""}], "a": null});
        assert_eq!(sorted_json(&v), r#"{"a":null,"b":[3,{"y":"q\"","z":1}]}"#);
    }

    #[test]
    fn a_made_up_call_id_is_positioned_but_never_handed_out_as_the_wires() {
        let mut ids = CallIds::default();
        ids.position("call_x");
        ids.position(&format!("{MADE_UP_ID}1"));
        assert_eq!(ids.len(), 2);
        assert_eq!(ids.raw().collect::<Vec<_>>(), ["call_x"]);
    }
}
