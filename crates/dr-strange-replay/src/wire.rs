//! A model call in canonical form, whatever wire format it was read from.
//!
//! Each format's reader produces these; the fold and the proxy consume them.

use crate::canon::Message;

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
