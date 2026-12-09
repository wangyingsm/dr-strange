//! The `[replay]` section of `drsg.toml`: what only the user knows about their
//! runs. Every field has a default, so an absent section is a valid one.

use serde::Deserialize;

/// The whole `[replay]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Text the user knows is noise (ROADMAP §19, level 2).
    pub normalise: Normalise,
}

/// `[replay.normalise]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Normalise {
    /// Replacements applied after the reader's own, in order.
    pub replace: Vec<Rule>,
}

/// One replacement: every match of `pattern` becomes `with`, taken literally.
///
/// It applies to node keys, so a rule too broad merges states the model saw
/// differently; every message it changed records its name.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// What the rule is called where it is reported; the pattern when omitted.
    #[serde(default)]
    pub name: Option<String>,
    /// A regular expression.
    pub pattern: String,
    /// What each match becomes.
    #[serde(default)]
    pub with: String,
}

impl Rule {
    /// The name it is reported under.
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.pattern)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn an_empty_section_is_the_default() {
        assert_eq!(parse(""), Config::default());
    }

    #[test]
    fn a_rule_without_a_name_is_reported_by_its_pattern() {
        let cfg = parse(
            r#"
            [normalise]
            replace = [
              { name = "date", pattern = '\d{4}-\d{2}-\d{2}', with = "$DATE" },
              { pattern = "x+" },
            ]
            "#,
        );
        let rules = &cfg.normalise.replace;
        assert_eq!((rules[0].name(), rules[0].with.as_str()), ("date", "$DATE"));
        assert_eq!((rules[1].name(), rules[1].with.as_str()), ("x+", ""));
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(toml::from_str::<Config>("[normalise]\nreplce = []").is_err());
    }
}
