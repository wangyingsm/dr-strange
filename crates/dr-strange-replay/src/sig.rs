//! A step's signature: what the model chose to do, with what it said about it
//! left out. `compare` aligns runs on it where their exact states never meet.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::canon::{Block, Message, NodeKey, Role, sorted_json};
use crate::config::{ArgRule, ToolSignature};

/// What an answer that calls no tool is signed as.
pub const ANSWER: &str = "answer";

/// A decimal in text, for `strip-trailing-zeros`.
static DECIMAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+\.\d+").expect("valid"));

/// One step's signature: each call as `tool(args)`, in order, or [`ANSWER`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sig(String);

impl Sig {
    /// The signature as stored.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The per-tool signing rules from `[replay.signature]`.
#[derive(Debug, Clone, Default)]
pub struct Signatures(BTreeMap<String, ToolSignature>);

impl Signatures {
    /// Signs every tool's calls with all of their arguments as recorded.
    pub fn none() -> Self {
        Self::default()
    }

    /// [`Signatures::none`], borrowed for as long as anything needs it.
    pub fn none_ref() -> &'static Self {
        static NONE: Signatures = Signatures(BTreeMap::new());
        &NONE
    }

    /// The rules `[replay.signature]` configures.
    pub fn new(rules: BTreeMap<String, ToolSignature>) -> Self {
        Self(rules)
    }

    /// The rules as one key, so runs signed under different rules can be told
    /// apart; `None` when there are none.
    pub fn fingerprint(&self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        for (tool, rule) in &self.0 {
            parts.push(tool.clone());
            parts.push(
                rule.args
                    .iter()
                    .map(|a| a.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            );
            parts.push(rule.ignore.join(","));
        }
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        Some(NodeKey::of("sig", &parts).as_str().to_string())
    }

    /// The signature of a model's answer; `None` for any other message.
    pub fn of(&self, msg: &Message) -> Option<Sig> {
        if msg.role != Role::Assistant {
            return None;
        }
        let calls: Vec<String> = msg
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::ToolUse { name, input, .. } => Some(self.call(name, input)),
                _ => None,
            })
            .collect();
        Some(Sig(if calls.is_empty() {
            ANSWER.to_string()
        } else {
            calls.join(" · ")
        }))
    }

    fn call(&self, name: &str, input: &str) -> String {
        let Some(rule) = self.0.get(name) else {
            return format!("{name}({input})");
        };
        let mut value: Value =
            serde_json::from_str(input).unwrap_or_else(|_| Value::String(input.to_string()));
        if let Value::Object(map) = &mut value {
            map.retain(|k, _| !rule.ignore.contains(k));
        }
        let value = rewrite(&value, &rule.args);
        format!("{name}({})", sorted_json(&value))
    }
}

/// `value` with each rule applied to every string and number it holds.
fn rewrite(value: &Value, rules: &[ArgRule]) -> Value {
    match value {
        Value::String(s) => Value::String(
            rules
                .iter()
                .fold(s.clone(), |s, rule| rewrite_str(&s, *rule)),
        ),
        Value::Number(n) if rules.contains(&ArgRule::StripTrailingZeros) => match n.as_f64() {
            Some(f) if !n.is_i64() && !n.is_u64() && f.fract() == 0.0 && f.abs() < 9e15 => {
                Value::from(f as i64)
            }
            _ => value.clone(),
        },
        Value::Array(items) => Value::Array(items.iter().map(|v| rewrite(v, rules)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), rewrite(v, rules)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn rewrite_str(s: &str, rule: ArgRule) -> String {
    match rule {
        ArgRule::StripWhitespace => s.chars().filter(|c| !c.is_whitespace()).collect(),
        ArgRule::StripTrailingZeros => DECIMAL
            .replace_all(s, |c: &regex::Captures<'_>| {
                c[0].trim_end_matches('0').trim_end_matches('.').to_string()
            })
            .into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::CallIds;

    fn answer(blocks: Vec<Block>) -> Message {
        Message {
            role: Role::Assistant,
            blocks,
        }
    }

    fn call(name: &str, input: Value) -> Block {
        Block::tool_use(&mut CallIds::default(), "x", name, &input)
    }

    fn rules(tool: &str, args: Vec<ArgRule>, ignore: &[&str]) -> Signatures {
        let mut map = BTreeMap::new();
        map.insert(
            tool.to_string(),
            ToolSignature {
                args,
                ignore: ignore.iter().map(|s| s.to_string()).collect(),
            },
        );
        Signatures::new(map)
    }

    #[test]
    fn an_answer_without_a_call_is_signed_as_an_answer_and_its_words_do_not_count() {
        let sigs = Signatures::none();
        let one = sigs.of(&answer(vec![Block::text("It is 4.")])).unwrap();
        let other = sigs.of(&answer(vec![Block::text("Four.")])).unwrap();
        assert_eq!(one.as_str(), ANSWER);
        assert_eq!(one, other);
    }

    #[test]
    fn calls_are_signed_in_order_with_their_arguments_and_narration_is_left_out() {
        let msg = answer(vec![
            Block::text("Let me look."),
            call("Read", serde_json::json!({"path": "a.rs"})),
            call("Grep", serde_json::json!({"pattern": "x", "path": "src"})),
        ]);
        assert_eq!(
            Signatures::none().of(&msg).unwrap().as_str(),
            r#"Read({"path":"a.rs"}) · Grep({"path":"src","pattern":"x"})"#
        );
    }

    #[test]
    fn only_a_models_answer_has_a_signature() {
        let msg = Message {
            role: Role::User,
            blocks: vec![Block::text("hi")],
        };
        assert_eq!(Signatures::none().of(&msg), None);
    }

    #[test]
    fn a_tools_rules_rewrite_its_arguments_and_leave_other_tools_alone() {
        let sigs = rules(
            "calc",
            vec![ArgRule::StripWhitespace, ArgRule::StripTrailingZeros],
            &["note"],
        );
        let signed = |name: &str, input: Value| {
            sigs.of(&answer(vec![call(name, input)]))
                .unwrap()
                .as_str()
                .to_string()
        };
        assert_eq!(
            signed(
                "calc",
                serde_json::json!({"expr": "2.50 * 3.0", "n": 4.0, "note": "hm"})
            ),
            r#"calc({"expr":"2.5*3","n":4})"#
        );
        assert_eq!(
            signed("calc", serde_json::json!({"expr": "2.5*3", "n": 4})),
            r#"calc({"expr":"2.5*3","n":4})"#,
            "two spellings of one call sign alike"
        );
        assert_eq!(
            signed("other", serde_json::json!({"expr": "2.50 * 3"})),
            r#"other({"expr":"2.50 * 3"})"#
        );
    }

    #[test]
    fn the_fingerprint_changes_with_the_rules() {
        assert_eq!(Signatures::none().fingerprint(), None);
        let a = rules("calc", vec![ArgRule::StripWhitespace], &[]);
        let b = rules("calc", vec![ArgRule::StripTrailingZeros], &[]);
        assert!(a.fingerprint().unwrap().starts_with("sig:"));
        assert_ne!(a.fingerprint(), b.fingerprint());
        assert_eq!(
            a.fingerprint(),
            rules("calc", vec![ArgRule::StripWhitespace], &[]).fingerprint()
        );
    }
}
