//! Text that differs between runs without the model seeing a different
//! conversation, and what to put in its place.
//!
//! A reader owns the built-in rules for its own format (ROADMAP §19, level 1);
//! rules a user configures (level 2) are added to the same set.

use std::cell::RefCell;
use std::collections::BTreeSet;

use regex::{NoExpand, Regex};

use crate::canon::NodeKey;
use crate::config::Rule;
use crate::error::{Error, Result};

/// One replacement; `named` when the user configured it, so where it fired is told.
#[derive(Debug, Clone)]
struct Replace {
    re: Regex,
    with: String,
    named: Option<String>,
}

/// Rules applied to every text part before it is canonicalised.
#[derive(Debug, Default, Clone)]
pub struct Noise {
    dropped: Vec<String>,
    replaced: Vec<Replace>,
    fired: RefCell<BTreeSet<String>>,
}

impl Noise {
    /// No rules: text is kept as the wire carried it.
    pub fn none() -> Self {
        Self::default()
    }

    /// Drops a text part that starts with `prefix`.
    pub fn drop_prefix(mut self, prefix: &str) -> Self {
        self.dropped.push(prefix.to_string());
        self
    }

    /// Replaces every match of `pattern` with `with`, taken literally.
    pub fn replace(mut self, pattern: &str, with: &str) -> Result<Self> {
        self.replaced.push(Replace {
            re: compile(pattern)?,
            with: with.to_string(),
            named: None,
        });
        Ok(self)
    }

    /// Adds the user's rules after the reader's own; each one's firings are recorded.
    pub fn with_rules(mut self, rules: &[Rule]) -> Result<Self> {
        for rule in rules {
            self.replaced.push(Replace {
                re: compile(&rule.pattern)?,
                with: rule.with.clone(),
                named: Some(rule.name().to_string()),
            });
        }
        Ok(self)
    }

    /// The user's rules as one key, so runs imported under different rules can
    /// be told apart; `None` when there are none.
    pub fn fingerprint(&self) -> Option<String> {
        let parts: Vec<&str> = self
            .replaced
            .iter()
            .filter_map(|r| r.named.as_deref().map(|n| [n, r.re.as_str(), &r.with]))
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| NodeKey::of("rules", &parts).as_str().to_string())
    }

    /// The user's rules that changed text since the last call, by name.
    pub fn take_fired(&self) -> Vec<String> {
        std::mem::take(&mut *self.fired.borrow_mut())
            .into_iter()
            .collect()
    }

    /// `text` with the rules applied, or `None` if a rule drops it or nothing
    /// is left: an empty text is nothing said, which clients drop when they
    /// send an answer back.
    pub fn clean(&self, text: &str) -> Option<String> {
        if self.dropped.iter().any(|p| text.starts_with(p.as_str())) {
            return None;
        }
        Some(self.rewrite(text)).filter(|t| !t.is_empty())
    }

    /// `text` with the replacements applied; never dropped.
    pub fn rewrite(&self, text: &str) -> String {
        let mut out = text.to_string();
        for r in &self.replaced {
            let next = r.re.replace_all(&out, NoExpand(&r.with));
            if let Some(name) = &r.named
                && *next != *out
            {
                self.fired.borrow_mut().insert(name.clone());
            }
            out = next.into_owned();
        }
        out
    }

    /// `value` with the replacements applied to every string it holds.
    pub fn rewrite_json(&self, value: &serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match value {
            Value::String(s) => Value::String(self.rewrite(s)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|v| self.rewrite_json(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), self.rewrite_json(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

fn compile(pattern: &str) -> Result<Regex> {
    Regex::new(pattern).map_err(|source| Error::Pattern {
        pattern: pattern.to_string(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_rules_keep_text_as_it_was() {
        assert_eq!(Noise::none().clean("a 12 b").as_deref(), Some("a 12 b"));
    }

    #[test]
    fn a_prefix_drops_the_part_and_a_pattern_rewrites_it() {
        let noise = Noise::none()
            .drop_prefix("x-header:")
            .replace(r"\d+ left", "N left")
            .unwrap();
        assert_eq!(noise.clean("x-header: id=7"), None);
        assert_eq!(
            noise.clean("12 left, 3 left").as_deref(),
            Some("N left, N left")
        );
    }

    #[test]
    fn a_dollar_in_the_replacement_is_kept_as_written() {
        let noise = Noise::none().replace(r"\d+", "$UID").unwrap();
        assert_eq!(noise.rewrite("u 1000"), "u $UID");
    }

    #[test]
    fn json_strings_are_rewritten_at_any_depth_and_never_dropped() {
        let noise = Noise::none()
            .drop_prefix("x-")
            .replace(r"\d+", "N")
            .unwrap();
        let v = serde_json::json!({"x-a": "x-7", "b": [1, "c 22"], "d": {"e": "3"}});
        assert_eq!(
            noise.rewrite_json(&v),
            serde_json::json!({"x-a": "x-N", "b": [1, "c N"], "d": {"e": "N"}})
        );
    }

    #[test]
    fn a_bad_pattern_is_named_in_the_error() {
        let err = Noise::none().replace("(", "").unwrap_err();
        assert!(err.to_string().contains("`(`"), "{err}");
    }

    fn rule(name: Option<&str>, pattern: &str, with: &str) -> Rule {
        Rule {
            name: name.map(str::to_string),
            pattern: pattern.to_string(),
            with: with.to_string(),
        }
    }

    #[test]
    fn a_users_rule_is_told_where_it_changed_text_and_a_built_in_one_is_not() {
        let noise = Noise::none()
            .replace(r"\d+ left", "N left")
            .unwrap()
            .with_rules(&[rule(Some("date"), r"\d{4}-\d{2}-\d{2}", "$DATE")])
            .unwrap();
        assert_eq!(noise.rewrite("3 left"), "N left");
        assert!(noise.take_fired().is_empty());
        assert_eq!(noise.rewrite("on 2026-12-10"), "on $DATE");
        assert_eq!(noise.take_fired(), ["date"]);
        assert!(noise.take_fired().is_empty(), "a take empties the record");
    }

    #[test]
    fn a_rule_that_matches_but_changes_nothing_has_not_fired() {
        let noise = Noise::none()
            .with_rules(&[rule(Some("same"), "a", "a")])
            .unwrap();
        noise.rewrite("aaa");
        assert!(noise.take_fired().is_empty());
    }

    #[test]
    fn the_fingerprint_is_the_users_rules_alone() {
        let built_in = Noise::none().replace("x", "y").unwrap();
        assert_eq!(built_in.fingerprint(), None);
        let one = Noise::none().with_rules(&[rule(None, "x", "y")]).unwrap();
        let other = Noise::none().with_rules(&[rule(None, "x", "z")]).unwrap();
        let again = built_in.with_rules(&[rule(None, "x", "y")]).unwrap();
        assert!(one.fingerprint().unwrap().starts_with("rules:"));
        assert_ne!(one.fingerprint(), other.fingerprint());
        assert_eq!(one.fingerprint(), again.fingerprint());
    }
}
