//! Claude Code's raw API bodies, as `OTEL_LOG_RAW_API_BODIES=file:<dir>` writes them.
//!
//! The directory holds an `index.jsonl` — one line per model call, naming its
//! session, request and message ids, timestamp, and the request and response
//! files beside it. The API is threaded: a conversation's first request
//! `create`s a thread carrying the system prompt, the tools and the task; every
//! later one `continue`s it, naming the response it follows
//! (`previous_message_id`) and carrying only what is new. One session may hold
//! several threads (a subagent opens its own), so a thread, not a session, is
//! one conversation.
//!
//! A body that cannot be read, or a `continue` whose thread this export does not
//! hold, is skipped and reported rather than failing the whole import.

use std::path::Path;

use ahash::AHashMap;
use serde_json::Value;

use crate::anthropic;
use crate::canon::{Block, CallIds, Message, Role};
use crate::error::{Error, Result};
use crate::noise::Noise;
use crate::wire::{Request, Response};

/// What the context a harness adds to a user's turn starts with: Claude Code's
/// reminders, and Codex's environment and instructions.
const CONTEXT: [&str; 4] = [
    "<system-reminder>",
    "<environment_context>",
    "<user_instructions>",
    "# AGENTS.md instructions",
];

/// One model call: the request as sent, and the answer.
#[derive(Debug, Clone)]
pub struct Exchange {
    /// When the call was made, as the index records it (RFC 3339).
    pub at: String,
    /// The API's id for the request.
    pub request_id: String,
    /// The id of the answer, which a later `continue` names.
    pub message_id: String,
    /// The request, canonicalised.
    pub request: Request,
    /// The answer, canonicalised.
    pub response: Response,
}

/// One conversation: a `create` and the `continue`s that follow it.
#[derive(Debug, Clone)]
pub struct Thread {
    /// The Claude Code session it ran in.
    pub session: String,
    /// Its model calls, in order.
    pub exchanges: Vec<Exchange>,
}

impl Thread {
    /// The task the user gave; see [`task_of`].
    pub fn task(&self) -> Option<String> {
        task_of(&self.exchanges.first()?.request.messages)
    }
}

/// A conversation's task: the text of its first user message that holds more
/// than the context a harness adds, with that context left out.
pub fn task_of(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .filter(|m| m.role == Role::User)
        .find_map(|user| {
            let parts: Vec<&str> = user
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Text(t) if !CONTEXT.iter().any(|c| t.starts_with(c)) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        })
}

/// A model call the reader left out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The request's id, as the index names it.
    pub request_id: String,
    /// What was wrong.
    pub reason: String,
}

/// What a directory held.
#[derive(Debug, Clone, Default)]
pub struct Export {
    /// Its conversations, in the order each began.
    pub threads: Vec<Thread>,
    /// The calls left out.
    pub skipped: Vec<Skipped>,
    /// The user's normalisation rules it was read under, as one key.
    pub rules: Option<String>,
}

/// The text Claude Code changes between runs without the model seeing a
/// different conversation: the billing header (per-request ids), the
/// remaining-token note, and the desktop app's per-session scratchpad path.
pub fn noise() -> Result<Noise> {
    Noise::none()
        .drop_prefix("x-anthropic-billing-header")
        .replace(
            r"<total_tokens>\d+ tokens left</total_tokens>",
            "<total_tokens>N tokens left</total_tokens>",
        )?
        .replace(r"/tmp/claude-\d+/s/\d+/", "/tmp/claude-$UID/s/$SESSION/")
}

/// Reads the export in `dir`, cleaning text with `noise`.
pub fn read(dir: &Path, noise: &Noise) -> Result<Export> {
    let mut entries = index(dir)?;
    entries.sort_by(|a, b| a.at.cmp(&b.at));
    let mut threads: Vec<(Thread, CallIds)> = Vec::new();
    let mut owner: AHashMap<String, usize> = AHashMap::new();
    let mut skipped = Vec::new();
    for entry in entries {
        match place(dir, &entry, noise, &mut threads, &owner) {
            Ok(at) => {
                owner.insert(entry.message_id, at);
            }
            Err(reason) => skipped.push(Skipped {
                request_id: entry.request_id,
                reason,
            }),
        }
    }
    Ok(Export {
        threads: threads.into_iter().map(|(t, _)| t).collect(),
        skipped,
        rules: noise.fingerprint(),
    })
}

/// One line of `index.jsonl`.
struct Entry {
    at: String,
    session: String,
    request_id: String,
    message_id: String,
    request_file: String,
    response_file: String,
}

fn index(dir: &Path) -> Result<Vec<Entry>> {
    let path = dir.join("index.jsonl");
    let text = std::fs::read_to_string(&path).map_err(|source| Error::Io {
        path: path.clone(),
        source,
    })?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(n, line)| {
            let v: Value = serde_json::from_str(line).map_err(|source| Error::Json {
                path: path.clone(),
                source,
            })?;
            let field = |name: &str| {
                v.get(name)
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| Error::Malformed {
                        format: "Claude Code index",
                        what: format!("line {} has no `{name}`", n + 1),
                    })
            };
            Ok(Entry {
                at: field("timestamp")?,
                session: field("session_id")?,
                request_id: field("request_id")?,
                message_id: field("message_id")?,
                request_file: field("request_file")?,
                response_file: field("response_file")?,
            })
        })
        .collect()
}

/// Reads one call into the thread it belongs to; returns that thread's index.
fn place(
    dir: &Path,
    entry: &Entry,
    noise: &Noise,
    threads: &mut Vec<(Thread, CallIds)>,
    owner: &AHashMap<String, usize>,
) -> std::result::Result<usize, String> {
    let body = body(dir, &entry.request_file)?;
    let thread = body.get("thread");
    let kind = thread.and_then(|t| t.get("type")).and_then(Value::as_str);
    let at = match kind {
        Some("create") => {
            threads.push((
                Thread {
                    session: entry.session.clone(),
                    exchanges: Vec::new(),
                },
                CallIds::default(),
            ));
            threads.len() - 1
        }
        Some("continue") => {
            let previous = thread
                .and_then(|t| t.get("previous_message_id"))
                .and_then(Value::as_str)
                .ok_or("a `continue` names no previous message")?;
            *owner
                .get(previous)
                .ok_or_else(|| format!("continues `{previous}`, which this export does not hold"))?
        }
        other => return Err(format!("thread type {other:?}")),
    };
    let ids = &mut threads[at].1;
    let request = anthropic::request(&body, ids, noise).map_err(|e| e.to_string())?;
    let answer = self::body(dir, &entry.response_file)?;
    let response = anthropic::response(&answer, ids, noise).map_err(|e| e.to_string())?;
    threads[at].0.exchanges.push(Exchange {
        at: entry.at.clone(),
        request_id: entry.request_id.clone(),
        message_id: entry.message_id.clone(),
        request,
        response,
    });
    Ok(at)
}

fn body(dir: &Path, file: &str) -> std::result::Result<Value, String> {
    let path = dir.join(file);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_is_the_first_user_text_past_what_the_harness_added() {
        let user = |texts: &[&str]| Message {
            role: Role::User,
            blocks: texts.iter().map(|t| Block::text(t)).collect(),
        };
        let codex = [
            user(&["<environment_context>\n  <cwd>/w</cwd>"]),
            user(&["read note.txt"]),
        ];
        assert_eq!(task_of(&codex).as_deref(), Some("read note.txt"));
        let claude = [user(&["<system-reminder>x</system-reminder>", "fix it"])];
        assert_eq!(task_of(&claude).as_deref(), Some("fix it"));
        assert_eq!(task_of(&[user(&["<user_instructions>x"])]), None);
    }
}
