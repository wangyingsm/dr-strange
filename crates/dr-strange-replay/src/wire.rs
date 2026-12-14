//! A model call in canonical form, whatever wire format it was read from.
//!
//! Each format's reader produces these; the fold and the proxy consume them.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::canon::{Message, sorted_json};

/// Body fields of no format that are neither the conversation nor a parameter.
const NOT_PARAMS: &[&str] = &["stream", "stream_options", "metadata", "user"];

/// A request body, canonicalised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The model asked for.
    pub model: Option<String>,
    /// The system prompt as a system message, when the request had one.
    pub system: Option<Message>,
    /// Each tool definition as sorted JSON, the list itself sorted.
    pub tools: Vec<String>,
    /// The conversation, in order.
    pub messages: Vec<Message>,
    /// For each message, the user's normalisation rules that changed it.
    pub rules: Vec<Vec<String>>,
    /// The user's normalisation rules that changed the system prompt.
    pub system_rules: Vec<String>,
    /// Every other field of the body that bears on the answer.
    pub params: Params,
}

/// A request's parameters: the fields of its body other than the conversation,
/// how it is delivered and who it is for, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Params(BTreeMap<String, Value>);

impl Params {
    /// The fields of `body` but `conversation` and those no format counts.
    pub fn of(body: &Value, conversation: &[&str]) -> Self {
        let Some(fields) = body.as_object() else {
            return Self::default();
        };
        Self(
            fields
                .iter()
                .filter(|(k, _)| {
                    !conversation.contains(&k.as_str()) && !NOT_PARAMS.contains(&k.as_str())
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    }

    /// Reads them back from [`Params::to_json`]; `None` when `text` is not an object.
    pub fn from_json(text: &str) -> Option<Self> {
        match serde_json::from_str(text) {
            Ok(Value::Object(fields)) => Some(Self(fields.into_iter().collect())),
            _ => None,
        }
    }

    /// As sorted JSON.
    pub fn to_json(&self) -> String {
        sorted_json(&Value::Object(self.0.clone().into_iter().collect()))
    }

    /// The value at `path`, its dots stepping into objects (`reasoning.effort`).
    pub fn get(&self, path: &str) -> Option<&Value> {
        let mut steps = path.split('.');
        let mut at = self.0.get(steps.next()?)?;
        for step in steps {
            at = at.get(step)?;
        }
        Some(at)
    }

    /// Sets the value at `path`, making the objects on the way.
    pub fn set(&mut self, path: &str, value: Value) {
        let steps: Vec<&str> = path.split('.').collect();
        match steps.split_first() {
            Some((only, [])) => {
                self.0.insert((*only).to_string(), value);
            }
            Some((first, rest)) => {
                let at = self.0.entry((*first).to_string()).or_insert(Value::Null);
                set_in(at, rest, value);
            }
            None => {}
        }
    }

    /// Only the values at `paths` that are set.
    pub fn pick(&self, paths: &[String]) -> Self {
        let mut out = Self::default();
        for path in paths {
            if let Some(v) = self.get(path) {
                out.set(path, v.clone());
            }
        }
        out
    }

    /// Whether the two hold one value, or none, at every one of `paths`.
    pub fn agree(&self, other: &Self, paths: &[String]) -> bool {
        paths.iter().all(|p| self.get(p) == other.get(p))
    }
}

/// What a response reports it cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Input tokens billed at the full rate.
    pub input: u64,
    /// Output tokens, thinking included.
    pub output: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the prompt cache.
    pub cache_write: u64,
}

/// A response body, canonicalised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The model that answered.
    pub model: Option<String>,
    /// Why it stopped, as the format names it (`end_turn`, `tool_calls`, …).
    pub stop_reason: Option<String>,
    /// The answer.
    pub message: Message,
    /// Its token counts.
    pub usage: Usage,
    /// The user's normalisation rules that changed the answer.
    pub rules: Vec<String>,
}

/// Sets `value` at `steps` under `at`, which becomes an object where it is not one.
fn set_in(at: &mut Value, steps: &[&str], value: Value) {
    if !at.is_object() {
        *at = Value::Object(serde_json::Map::new());
    }
    let (Value::Object(fields), Some((first, rest))) = (at, steps.split_first()) else {
        return;
    };
    if rest.is_empty() {
        fields.insert((*first).to_string(), value);
    } else {
        set_in(fields.entry(*first).or_insert(Value::Null), rest, value);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn params_leave_out_the_conversation_and_delivery_and_step_into_objects() {
        let body = json!({"model": "m", "messages": [], "stream": true, "user": "u",
            "thinking": {"type": "disabled"}, "reasoning": {"effort": "high"}, "temperature": 0});
        let params = Params::of(&body, &["model", "messages"]);
        assert_eq!(
            params.to_json(),
            r#"{"reasoning":{"effort":"high"},"temperature":0,"thinking":{"type":"disabled"}}"#
        );
        assert_eq!(params.get("reasoning.effort"), Some(&json!("high")));
        assert_eq!(params.get("reasoning.summary"), None);
        assert_eq!(Params::from_json(&params.to_json()), Some(params.clone()));
        assert_eq!(Params::from_json("[]"), None);
        let names = [
            "thinking".to_string(),
            "reasoning.effort".to_string(),
            "n".to_string(),
        ];
        assert_eq!(
            params.pick(&names).to_json(),
            r#"{"reasoning":{"effort":"high"},"thinking":{"type":"disabled"}}"#
        );
        let other = Params::of(
            &json!({"thinking": {"type": "disabled"}, "reasoning": {"effort": "high", "summary": "auto"}}),
            &[],
        );
        assert!(
            params.agree(&other, &names),
            "only the paths named are compared"
        );
        assert!(
            !params.agree(&Params::default(), &names),
            "unset is a value of its own"
        );
    }

    #[test]
    fn setting_a_path_makes_the_objects_on_the_way_and_keeps_their_other_fields() {
        let mut params = Params::of(&json!({"reasoning": {"summary": "auto"}, "n": 1}), &[]);
        params.set("reasoning.effort", json!("low"));
        params.set("n", json!(2));
        params.set("a.b.c", json!(true));
        assert_eq!(
            params.to_json(),
            r#"{"a":{"b":{"c":true}},"n":2,"reasoning":{"effort":"low","summary":"auto"}}"#
        );
    }
}
