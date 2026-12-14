//! The `[replay]` section of `drsg.toml`: what only the user knows about their
//! runs. Every field has a default, so an absent section is a valid one.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

use crate::live::Format;

/// The whole `[replay]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Text the user knows is noise (ROADMAP §19, level 2).
    pub normalise: Normalise,
    /// `[replay.signature.<tool>]`: how a call to that tool is signed.
    pub signature: BTreeMap<String, ToolSignature>,
    /// `[[replay.check]]`: assertions over a finished run.
    pub check: Vec<CheckRule>,
    /// `[[replay.judge]]`: a model's verdict on a finished run, against a rubric.
    pub judge: Vec<JudgeRule>,
    /// `[replay.upstream]`: where `drsg serve` sends a call it does not replay.
    pub upstream: Upstream,
    /// How long a provider may take to answer one call, unless its upstream sets its own.
    pub upstream_timeout_secs: TimeoutSecs,
    /// The request parameters a recorded answer must share with a call to be served it.
    #[serde(rename = "match")]
    pub matched: Matched,
    /// The token usage a replayed answer's body reports to the caller.
    pub replayed_usage: ReplayedUsage,
    /// `[replay.mcp.<name>]`: the HTTP MCP servers `drsg serve` stands in front of.
    pub mcp: BTreeMap<String, McpServer>,
}

/// Request parameters by path (`reasoning.effort`): a recorded answer is served
/// only to a call that sets each one as its recording did, or leaves it unset alike.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Matched(pub Vec<String>);

/// What a replayed answer's body says it cost: what the recording spent, or
/// nothing, for an agent that adds up `usage` and sees no headers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplayedUsage {
    /// The usage the recorded answer reported.
    #[default]
    Recorded,
    /// Every count in its usage zero.
    Zero,
}

impl Default for Matched {
    fn default() -> Self {
        Self(
            [
                "thinking",
                "reasoning_effort",
                "reasoning.effort",
                "output_config.effort",
                "generationConfig.thinkingConfig",
            ]
            .map(String::from)
            .to_vec(),
        )
    }
}

impl Config {
    /// How long a call in `format` may wait for its provider, and the setting that says so.
    pub fn upstream_timeout(&self, format: Format) -> UpstreamTimeout {
        let (own, setting) = match format {
            Format::Anthropic => (
                self.upstream.anthropic_timeout_secs,
                "anthropic_timeout_secs",
            ),
            Format::OpenAi | Format::Responses => {
                (self.upstream.openai_timeout_secs, "openai_timeout_secs")
            }
            Format::Gemini => (self.upstream.gemini_timeout_secs, "gemini_timeout_secs"),
        };
        match own {
            Some(secs) => UpstreamTimeout {
                secs,
                setting: format!("[replay.upstream] {setting}"),
            },
            None => UpstreamTimeout {
                secs: self.upstream_timeout_secs,
                setting: "[replay] upstream_timeout_secs".into(),
            },
        }
    }
}

/// A number of seconds to wait, never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "u64")]
pub struct TimeoutSecs(u64);

impl TimeoutSecs {
    /// The seconds.
    pub fn get(self) -> u64 {
        self.0
    }

    /// As a duration.
    pub fn duration(self) -> Duration {
        Duration::from_secs(self.0)
    }
}

impl Default for TimeoutSecs {
    fn default() -> Self {
        Self(600)
    }
}

impl TryFrom<u64> for TimeoutSecs {
    type Error = String;

    fn try_from(secs: u64) -> Result<Self, Self::Error> {
        if secs == 0 {
            return Err("a timeout of 0 s would fail every call".into());
        }
        Ok(Self(secs))
    }
}

/// The limit on one upstream call and the setting it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamTimeout {
    /// The limit.
    pub secs: TimeoutSecs,
    /// Where it is set, as `drsg.toml` names it.
    pub setting: String,
}

/// One `[replay.mcp.<name>]`: an HTTP MCP server, reached through
/// `/replay/{plane}/mcp/<name>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServer {
    /// The server's streamable-HTTP endpoint.
    pub url: String,
}

/// The base URL of each provider's API, under which a call's own path is sent.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Upstream {
    /// Anthropic Messages.
    pub anthropic: String,
    /// OpenAI Chat Completions.
    pub openai: String,
    /// Gemini `generateContent`.
    pub gemini: String,
    /// Anthropic's own limit on one call, in place of `upstream_timeout_secs`.
    pub anthropic_timeout_secs: Option<TimeoutSecs>,
    /// OpenAI's own limit on one call, Chat Completions and Responses alike.
    pub openai_timeout_secs: Option<TimeoutSecs>,
    /// Gemini's own limit on one call.
    pub gemini_timeout_secs: Option<TimeoutSecs>,
}

impl Default for Upstream {
    fn default() -> Self {
        Self {
            anthropic: "https://api.anthropic.com".into(),
            openai: "https://api.openai.com".into(),
            gemini: "https://generativelanguage.googleapis.com".into(),
            anthropic_timeout_secs: None,
            openai_timeout_secs: None,
            gemini_timeout_secs: None,
        }
    }
}

/// One `[[replay.check]]`: a name and exactly one assertion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckRule {
    /// What the check is reported under; unique among checks.
    pub name: String,
    /// Passes when the run's final answer matches this regular expression.
    pub final_matches: Option<String>,
    /// Passes when every number in the final answer appears in a tool result
    /// or in what the user said.
    pub grounded_numbers: bool,
}

/// One `[[replay.judge]]`: a model asked whether a run's outcome meets a rubric.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JudgeRule {
    /// What the verdict is reported under; unique among checks and judges.
    pub name: String,
    /// What a passing outcome is, in the user's words.
    pub rubric: String,
    /// The provider preset or base URL the model is reached through; `openai` when absent.
    pub provider: Option<String>,
    /// The model; the provider's default when absent.
    pub model: Option<String>,
    /// Times the model is asked per run; more than one takes the majority.
    pub samples: u32,
    /// The check the verdicts are calibrated against; every check together when absent.
    pub against: Option<String>,
    /// Runs judged by both before the verdicts may be used.
    pub min_runs: usize,
    /// Cohen's kappa against the check before the verdicts may be used.
    pub min_kappa: Threshold,
}

impl Default for JudgeRule {
    fn default() -> Self {
        Self {
            name: String::new(),
            rubric: String::new(),
            provider: None,
            model: None,
            samples: 1,
            against: None,
            min_runs: 20,
            min_kappa: Threshold(0.6),
        }
    }
}

impl CheckRule {
    /// Whether nothing is written in it: a `[[replay.check]]` left empty is no check.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl JudgeRule {
    /// Whether nothing is written in it: a `[[replay.judge]]` left empty is no judge.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A fractional threshold in a config, compared by value.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(transparent)]
pub struct Threshold(pub f64);

impl PartialEq for Threshold {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for Threshold {}

/// How one tool's calls are signed; for `sig` only, never for a node key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolSignature {
    /// Rewrites applied to every argument value.
    pub args: Vec<ArgRule>,
    /// Top-level arguments left out of the signature.
    pub ignore: Vec<String>,
}

/// One rewrite of an argument value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArgRule {
    /// Removes all whitespace from string values.
    StripWhitespace,
    /// Writes decimals without trailing zeros: `2.50` as `2.5`, `3.0` as `3`.
    StripTrailingZeros,
}

impl ArgRule {
    /// The name it is written under in `drsg.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            ArgRule::StripWhitespace => "strip-whitespace",
            ArgRule::StripTrailingZeros => "strip-trailing-zeros",
        }
    }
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
    fn an_mcp_server_is_named_with_its_url() {
        let cfg = parse("[mcp.fs]\nurl = \"http://127.0.0.1:9000/mcp\"\n");
        assert_eq!(cfg.mcp["fs"].url, "http://127.0.0.1:9000/mcp");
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
    fn a_tools_signature_names_its_rewrites_and_the_arguments_it_ignores() {
        let cfg = parse(
            r#"
            [signature.calc]
            args = ["strip-whitespace", "strip-trailing-zeros"]
            [signature.Bash]
            ignore = ["description"]
            "#,
        );
        let calc = &cfg.signature["calc"];
        assert_eq!(
            calc.args,
            [ArgRule::StripWhitespace, ArgRule::StripTrailingZeros]
        );
        assert_eq!(cfg.signature["Bash"].ignore, ["description"]);
        assert!(toml::from_str::<Config>("[signature.x]\nargs = [\"trim\"]").is_err());
    }

    #[test]
    fn checks_are_read_in_order_and_an_unknown_assertion_is_refused() {
        let cfg = parse(
            r#"
            [[check]]
            name = "south"
            final_matches = '(?i)south'
            [[check]]
            name = "grounded"
            grounded_numbers = true
            "#,
        );
        let names: Vec<&str> = cfg.check.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["south", "grounded"]);
        assert_eq!(cfg.check[0].final_matches.as_deref(), Some("(?i)south"));
        assert!(cfg.check[1].grounded_numbers);
        assert!(toml::from_str::<Config>("[[check]]\nname = \"x\"\ncommand = \"a.sh\"").is_err());
    }

    #[test]
    fn a_judge_left_empty_is_empty_and_one_with_any_field_is_not() {
        let cfg = parse("[[judge]]\n[[judge]]\nsamples = 3\n");
        assert!(cfg.judge[0].is_empty());
        assert!(!cfg.judge[1].is_empty());
    }

    #[test]
    fn upstreams_default_to_the_public_apis_and_each_may_be_moved() {
        assert_eq!(parse("").upstream.openai, "https://api.openai.com");
        let cfg = parse("[upstream]\nopenai = \"http://127.0.0.1:11434\"");
        assert_eq!(cfg.upstream.openai, "http://127.0.0.1:11434");
        assert_eq!(cfg.upstream.anthropic, "https://api.anthropic.com");
    }

    #[test]
    fn an_upstreams_own_timeout_wins_over_the_sections_and_names_its_setting() {
        let limit = parse("").upstream_timeout(Format::Gemini);
        assert_eq!(
            (limit.secs.get(), limit.setting.as_str()),
            (600, "[replay] upstream_timeout_secs")
        );
        let cfg = parse("upstream_timeout_secs = 900\n[upstream]\nopenai_timeout_secs = 3600");
        let openai = cfg.upstream_timeout(Format::Responses);
        assert_eq!(
            (openai.secs.get(), openai.setting.as_str()),
            (3600, "[replay.upstream] openai_timeout_secs")
        );
        assert_eq!(cfg.upstream_timeout(Format::Anthropic).secs.get(), 900);
        assert!(toml::from_str::<Config>("upstream_timeout_secs = 0").is_err());
    }

    #[test]
    fn answers_are_matched_on_thinking_and_effort_unless_the_user_names_others() {
        assert!(
            parse("")
                .matched
                .0
                .contains(&"reasoning_effort".to_string())
        );
        assert_eq!(
            parse("match = [\"temperature\"]").matched.0,
            ["temperature"]
        );
        assert!(parse("match = []").matched.0.is_empty());
    }

    #[test]
    fn a_replayed_answer_reports_the_recorded_usage_unless_set_to_zero() {
        assert_eq!(parse("").replayed_usage, ReplayedUsage::Recorded);
        assert_eq!(
            parse("replayed_usage = \"zero\"").replayed_usage,
            ReplayedUsage::Zero
        );
        assert!(toml::from_str::<Config>("replayed_usage = \"none\"").is_err());
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(toml::from_str::<Config>("[normalise]\nreplce = []").is_err());
    }
}
