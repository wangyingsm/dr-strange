//! Text that differs between runs without the model seeing a different
//! conversation, and what to put in its place.
//!
//! A reader owns the built-in rules for its own format (ROADMAP §19, level 1);
//! rules a user configures (level 2) are added to the same set.

use regex::Regex;

use crate::error::{Error, Result};

/// Rules applied to every text part before it is canonicalised.
#[derive(Debug, Default, Clone)]
pub struct Noise {
    dropped: Vec<String>,
    replaced: Vec<(Regex, String)>,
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

    /// Replaces every match of `pattern` with `with`.
    pub fn replace(mut self, pattern: &str, with: &str) -> Result<Self> {
        let re = Regex::new(pattern).map_err(|source| Error::Pattern {
            pattern: pattern.to_string(),
            source,
        })?;
        self.replaced.push((re, with.to_string()));
        Ok(self)
    }

    /// `text` with the rules applied, or `None` if a rule drops it.
    pub fn clean(&self, text: &str) -> Option<String> {
        if self.dropped.iter().any(|p| text.starts_with(p.as_str())) {
            return None;
        }
        let mut out = text.to_string();
        for (re, with) in &self.replaced {
            out = re.replace_all(&out, with.as_str()).into_owned();
        }
        Some(out)
    }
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
    fn a_bad_pattern_is_named_in_the_error() {
        let err = Noise::none().replace("(", "").unwrap_err();
        assert!(err.to_string().contains("`(`"), "{err}");
    }
}
