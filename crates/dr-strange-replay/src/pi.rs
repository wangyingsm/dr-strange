//! pi's session files, read into the model calls they record.
//!
//! A session file is a tree of entries joined by `parentId`; each assistant
//! message is one call, asked in the context pi builds from its parent: the
//! branch up to it, the latest compaction's summary in place of what it
//! summarised, each context edit applied, and pi's own messages (`!` commands,
//! summaries, custom messages) turned into user text. Assistant turns that
//! failed or were aborted are left out of later contexts, and a tool call left
//! unanswered gets pi's "No result provided". What is read is pi's record, not
//! the body sent: tool definitions are not in the file, so a call's tools are
//! unknown and empty. pi's extension records the exact requests.
//!
//! That extension (`integrations/pi`) pushes each call as it ends: the body
//! sent, as pi's `before_provider_request` saw it, and the provider's stream
//! events, as its `provider_stream_event` saw them. [`pushed`] rebuilds the
//! stream those events came in and assembles it as the proxy assembles a
//! relayed one, so the answer kept is a wire body a replay can serve.

use std::path::{Path, PathBuf};

use ahash::AHashMap;
use serde_json::{Value, json};

use crate::anthropic;
use crate::canon::CallIds;
use crate::claude_code::{Exchange, Export, Skipped};
use crate::codebuddy::{Open, place};
use crate::error::{Error, Result};
use crate::live::Format;
use crate::noise::Noise;
use crate::sse;

const COMPACTION_PREFIX: &str = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
const COMPACTION_SUFFIX: &str = "\n</summary>";
const BRANCH_PREFIX: &str =
    "The following is a summary of a branch that this conversation came back from:\n\n<summary>\n";
const BRANCH_SUFFIX: &str = "</summary>";

/// The wire format of one of pi's APIs, when it is one replay reads.
pub fn format_of(api: &str) -> Option<Format> {
    match api {
        "anthropic-messages" => Some(Format::Anthropic),
        "openai-completions" => Some(Format::OpenAi),
        "openai-responses" | "openai-codex-responses" | "azure-openai-responses" => {
            Some(Format::Responses)
        }
        "google-generative-ai" | "google-gemini-cli" | "google-vertex" => Some(Format::Gemini),
        _ => None,
    }
}

/// A call the extension pushed, as its format's request and whole answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Pushed {
    /// The wire format it was made in.
    pub format: Format,
    /// The request body sent.
    pub request: Value,
    /// The answer its stream adds up to.
    pub answer: Value,
}

/// Reads a pushed call: `{api, request, events}`.
pub fn pushed(body: &Value) -> std::result::Result<Pushed, String> {
    let api = s(body, "api");
    let format =
        format_of(&api).ok_or_else(|| format!("pi's `{api}` API is not one replay reads"))?;
    let request = body
        .get("request")
        .filter(|r| r.is_object())
        .ok_or("the call has no request body")?
        .clone();
    let events = body
        .get("events")
        .and_then(Value::as_array)
        .filter(|e| !e.is_empty())
        .ok_or("the call has no stream events")?;
    let answer =
        sse::assemble(format, stream(format, events).as_bytes()).map_err(|e| e.to_string())?;
    Ok(Pushed {
        format,
        request,
        answer,
    })
}

/// The stream a provider sent, rebuilt from its parsed events.
fn stream(format: Format, events: &[Value]) -> String {
    match format {
        Format::Gemini => Value::Array(events.to_vec()).to_string(),
        Format::OpenAi => {
            let mut out: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
            out.push_str("data: [DONE]\n\n");
            out
        }
        Format::Anthropic | Format::Responses => events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", s(e, "type")))
            .collect(),
    }
}

/// Reads one session file, or every `.jsonl` under a directory, cleaning text
/// with `noise`.
pub fn read(path: &Path, noise: &Noise) -> Result<Export> {
    let mut files = Vec::new();
    collect(path, &mut files)?;
    files.sort();
    let mut export = Export {
        rules: noise.fingerprint(),
        ..Export::default()
    };
    for file in files {
        let text = std::fs::read_to_string(&file).map_err(|source| Error::Io {
            path: file.clone(),
            source,
        })?;
        session(&text, noise, &mut export);
    }
    Ok(export)
}

fn collect(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    if !std::fs::metadata(path).map_err(io)?.is_dir() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    for entry in std::fs::read_dir(path).map_err(io)? {
        let p = entry.map_err(io)?.path();
        if p.is_dir() {
            collect(&p, out)?;
        } else if p.extension().is_some_and(|e| e == "jsonl") {
            out.push(p);
        }
    }
    Ok(())
}

/// Adds one session's calls to `export`.
fn session(text: &str, noise: &Noise, export: &mut Export) {
    let entries: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let by_id: AHashMap<&str, &Value> = entries
        .iter()
        .filter_map(|e| Some((e.get("id")?.as_str()?, e)))
        .collect();
    let id = entries
        .iter()
        .find(|e| s(e, "type") == "session")
        .map(|e| s(e, "id"))
        .unwrap_or_default();
    let mut open: Vec<Open> = Vec::new();
    for entry in &entries {
        let message = &entry["message"];
        if s(entry, "type") != "message" || s(message, "role") != "assistant" {
            continue;
        }
        let request_id = Some(s(message, "responseId"))
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| s(entry, "id"));
        if failed(message) {
            export.skipped.push(Skipped {
                request_id,
                reason: match s(message, "errorMessage") {
                    why if why.is_empty() => format!("it ended {}", s(message, "stopReason")),
                    why => format!("it ended {}: {why}", s(message, "stopReason")),
                },
            });
            continue;
        }
        let context = context(&by_id, entry.get("parentId").and_then(Value::as_str));
        match call(&context, message, noise) {
            Ok((whole, response)) => {
                let exchange = Exchange {
                    at: s(entry, "timestamp"),
                    message_id: request_id.clone(),
                    request_id,
                    request: whole.clone(),
                    response,
                };
                place(export, &mut open, &id, whole, exchange);
            }
            Err(reason) => export.skipped.push(Skipped { request_id, reason }),
        }
    }
}

/// The messages pi sends for a call whose parent entry is `leaf`.
fn context(by_id: &AHashMap<&str, &Value>, leaf: Option<&str>) -> Vec<Value> {
    let mut path = Vec::new();
    let mut at = leaf;
    while let Some(id) = at {
        let Some(entry) = by_id.get(id) else { break };
        path.push(*entry);
        at = entry.get("parentId").and_then(Value::as_str);
    }
    path.reverse();
    let entries = match path.iter().rposition(|e| s(e, "type") == "compaction") {
        None => path,
        Some(at) => {
            let compaction = path[at];
            let first = s(compaction, "firstKeptEntryId");
            let kept = path[..at]
                .iter()
                .skip_while(|e| s(e, "id") != first)
                .filter(|e| !(s(e, "type") == "message" && s(&e["message"], "role") == "system"));
            std::iter::once(compaction)
                .chain(kept.copied())
                .chain(path[at + 1..].iter().copied())
                .collect()
        }
    };
    let mut edits: AHashMap<String, &Value> = AHashMap::new();
    for e in entries.iter().filter(|e| s(e, "type") == "context_edit") {
        edits.insert(s(e, "targetId"), *e);
    }
    let messages = entries.iter().enumerate().flat_map(|(i, e)| {
        if i > 0 && s(e, "type") == "compaction" {
            return Vec::new();
        }
        project(e, edits.get(&s(e, "id")).copied())
    });
    transform(messages.filter_map(to_llm).collect())
}

/// An entry's messages, with its latest context edit applied.
fn project(entry: &Value, edit: Option<&Value>) -> Vec<Value> {
    let messages = match s(entry, "type").as_str() {
        "message" => vec![entry["message"].clone()],
        "custom_message" => vec![json!({"role": "custom", "content": entry["content"]})],
        "branch_summary" if !s(entry, "summary").is_empty() => {
            vec![json!({"role": "user", "content": format!(
                "{BRANCH_PREFIX}{}{BRANCH_SUFFIX}", s(entry, "summary"))})]
        }
        "compaction" => {
            let summary = json!({"role": "user", "content": format!(
                "{COMPACTION_PREFIX}{}{COMPACTION_SUFFIX}", s(entry, "summary"))});
            match entry.get("systemMessage").filter(|m| !m.is_null()) {
                Some(system) => vec![system.clone(), summary],
                None => vec![summary],
            }
        }
        _ => Vec::new(),
    };
    let Some(edit) = edit else { return messages };
    let replacement = &edit["replacement"];
    if replacement.is_null() {
        return Vec::new();
    }
    messages
        .into_iter()
        .map(|mut m| {
            let role = s(&m, "role");
            if ["user", "assistant", "toolResult", "custom"].contains(&role.as_str()) {
                let content = match &replacement["content"] {
                    Value::String(t) if role == "assistant" || role == "toolResult" => {
                        json!([{"type": "text", "text": t}])
                    }
                    other => other.clone(),
                };
                m["content"] = content;
            }
            m
        })
        .collect()
}

/// pi's own messages as the user text the model sees, as `convertToLlm` does.
fn to_llm(m: Value) -> Option<Value> {
    match s(&m, "role").as_str() {
        "bashExecution" => {
            if m.get("excludeFromContext").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            Some(json!({"role": "user", "content": bash_text(&m)}))
        }
        "custom" => Some(json!({"role": "user", "content": m["content"]})),
        "system" | "user" | "assistant" | "toolResult" => Some(m),
        _ => None,
    }
}

fn bash_text(m: &Value) -> String {
    let mut text = format!("Ran `{}`\n", s(m, "command"));
    let output = s(m, "output");
    if output.is_empty() {
        text.push_str("(no output)");
    } else {
        text.push_str(&format!("```\n{output}\n```"));
    }
    let code = m.get("exitCode").and_then(Value::as_i64);
    if m.get("cancelled").and_then(Value::as_bool) == Some(true) {
        text.push_str("\n\n(command cancelled)");
    } else if let Some(code) = code.filter(|c| *c != 0) {
        text.push_str(&format!("\n\nCommand exited with code {code}"));
    }
    let full = s(m, "fullOutputPath");
    if m.get("truncated").and_then(Value::as_bool) == Some(true) && !full.is_empty() {
        text.push_str(&format!("\n\n[Output truncated. Full output: {full}]"));
    }
    text
}

/// Failed turns dropped, and unanswered tool calls answered as pi-ai does.
fn transform(messages: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::with_capacity(messages.len());
    let mut pending: Vec<(String, String)> = Vec::new();
    let flush = |out: &mut Vec<Value>, pending: &mut Vec<(String, String)>| {
        for (id, name) in pending.drain(..) {
            out.push(
                json!({"role": "toolResult", "toolCallId": id, "toolName": name,
                "isError": true, "content": [{"type": "text", "text": "No result provided"}]}),
            );
        }
    };
    for m in messages {
        match s(&m, "role").as_str() {
            "assistant" => {
                flush(&mut out, &mut pending);
                if failed(&m) {
                    continue;
                }
                pending = parts(&m)
                    .filter(|p| s(p, "type") == "toolCall")
                    .map(|p| (s(p, "id"), s(p, "name")))
                    .collect();
                out.push(m);
            }
            "toolResult" => {
                let id = s(&m, "toolCallId");
                pending.retain(|(p, _)| *p != id);
                out.push(m);
            }
            _ => {
                flush(&mut out, &mut pending);
                out.push(m);
            }
        }
    }
    out
}

/// One call's whole request and its answer, read as Anthropic Messages.
fn call(
    context: &[Value],
    answer: &Value,
    noise: &Noise,
) -> std::result::Result<(crate::wire::Request, crate::wire::Response), String> {
    let lead = context
        .iter()
        .take_while(|m| s(m, "role") == "system")
        .count();
    let system: Vec<Value> = context[..lead]
        .iter()
        .map(|m| json!({"type": "text", "text": s(m, "content")}))
        .collect();
    let mut messages: Vec<Value> = Vec::new();
    for m in &context[lead..] {
        let (role, content) = match s(m, "role").as_str() {
            "toolResult" => (
                "user",
                vec![
                    json!({"type": "tool_result", "tool_use_id": s(m, "toolCallId"),
                "is_error": m.get("isError").and_then(Value::as_bool) == Some(true),
                "content": m["content"]}),
                ],
            ),
            "assistant" => ("assistant", parts(m).map(block).collect()),
            "system" => (
                "system",
                vec![json!({"type": "text", "text": s(m, "content")})],
            ),
            _ => ("user", content(m).into_iter().map(block).collect()),
        };
        let merge = role == "user"
            && s(m, "role") == "toolResult"
            && messages.last().is_some_and(|last| {
                s(last, "role") == "user"
                    && last["content"][0]["type"].as_str() == Some("tool_result")
            });
        match messages.last_mut() {
            Some(last) if merge => {
                if let Some(blocks) = last["content"].as_array_mut() {
                    blocks.extend(content);
                }
            }
            _ => messages.push(json!({"role": role, "content": content})),
        }
    }
    let mut body = json!({"model": s(answer, "model"), "messages": messages});
    if !system.is_empty() {
        body["system"] = Value::Array(system);
    }
    let usage = &answer["usage"];
    let response = json!({
        "id": s(answer, "responseId"),
        "model": s(answer, "model"),
        "stop_reason": s(answer, "stopReason"),
        "content": parts(answer).map(block).collect::<Vec<_>>(),
        "usage": {"input_tokens": usage["input"], "output_tokens": usage["output"],
            "cache_read_input_tokens": usage["cacheRead"],
            "cache_creation_input_tokens": usage["cacheWrite"]},
    });
    let mut ids = CallIds::default();
    let request = anthropic::request(&body, &mut ids, noise).map_err(|e| e.to_string())?;
    let response = anthropic::response(&response, &mut ids, noise).map_err(|e| e.to_string())?;
    Ok((request, response))
}

/// A message's content as parts, a bare string as one text part.
fn content(m: &Value) -> Vec<Value> {
    match &m["content"] {
        Value::String(t) => vec![json!({"type": "text", "text": t})],
        Value::Array(parts) => parts.clone(),
        _ => Vec::new(),
    }
}

fn parts(m: &Value) -> impl Iterator<Item = &Value> {
    m["content"].as_array().into_iter().flatten()
}

/// One pi content part as an Anthropic content block.
fn block(p: impl std::borrow::Borrow<Value>) -> Value {
    let p = p.borrow();
    match s(p, "type").as_str() {
        "thinking" => json!({"type": "thinking", "thinking": s(p, "thinking")}),
        "toolCall" => json!({"type": "tool_use", "id": s(p, "id"), "name": s(p, "name"),
            "input": p.get("arguments").cloned().unwrap_or(json!({}))}),
        _ => p.clone(),
    }
}

/// Whether an assistant turn failed or was aborted.
fn failed(m: &Value) -> bool {
    matches!(s(m, "stopReason").as_str(), "error" | "aborted")
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::{Block, Role};

    fn message(id: &str, parent: &str, message: Value) -> Value {
        json!({"type": "message", "id": id, "parentId": parent,
            "timestamp": format!("2026-12-10T10:00:0{}.000Z", id.len()), "message": message})
    }

    fn assistant(id: &str, content: Value, stop: &str) -> Value {
        json!({"role": "assistant", "api": "openai-completions", "model": "m",
            "responseId": id, "stopReason": stop, "content": content,
            "usage": {"input": 10, "output": 2, "cacheRead": 5, "cacheWrite": 0}})
    }

    fn user(text: &str) -> Value {
        json!({"role": "user", "content": [{"type": "text", "text": text}]})
    }

    fn file(dir: &Path, lines: &[Value]) -> PathBuf {
        let path = dir.join("2026-12-10T10-00-00-000Z_s1.jsonl");
        let text: Vec<String> = lines.iter().map(Value::to_string).collect();
        std::fs::write(&path, text.join("\n") + "\n").unwrap();
        path
    }

    /// A session: a tool round trip, an aborted turn, a `!` command, a branch
    /// back to the first answer, and a compaction with an edit after it.
    fn session_lines() -> Vec<Value> {
        let call = json!({"type": "toolCall", "id": "t1", "name": "ls", "arguments": {"p": "."}});
        vec![
            json!({"type": "session", "version": 3, "id": "s1", "timestamp": "x", "cwd": "/w"}),
            json!({"type": "model_change", "id": "a", "parentId": null}),
            message("b", "a", json!({"role": "system", "content": "be brief"})),
            message("c", "b", user("list")),
            message(
                "d",
                "c",
                assistant(
                    "r1",
                    json!([{"type": "thinking", "thinking": "hm",
                "thinkingSignature": "x"}, call]),
                    "toolUse",
                ),
            ),
            message(
                "e",
                "d",
                json!({"role": "toolResult", "toolCallId": "t1", "toolName": "ls",
                "isError": false, "content": [{"type": "text", "text": "a.txt"}]}),
            ),
            message("ff", "e", assistant("r2", json!([]), "aborted")),
            message(
                "gg",
                "ff",
                json!({"role": "bashExecution", "command": "pwd",
                "output": "/w", "exitCode": 0}),
            ),
            message(
                "hh",
                "gg",
                assistant("r3", json!([{"type": "text", "text": "a.txt"}]), "stop"),
            ),
            message("ii", "d", user("never mind")),
            message(
                "jjj",
                "ii",
                assistant("r4", json!([{"type": "text", "text": "ok"}]), "stop"),
            ),
            json!({"type": "compaction", "id": "kkk", "parentId": "jjj", "summary": "listed",
                "firstKeptEntryId": "jjj", "tokensBefore": 9}),
            json!({"type": "context_edit", "id": "lll", "parentId": "kkk", "targetId": "jjj",
                "replacement": {"content": "OK."}}),
            message("mmm", "lll", user("again")),
            message(
                "nnnn",
                "mmm",
                assistant("r5", json!([{"type": "text", "text": "done"}]), "stop"),
            ),
        ]
    }

    #[test]
    fn a_session_is_read_as_the_contexts_pi_sends() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path(), &session_lines());
        let export = read(&path, &Noise::none()).unwrap();
        assert_eq!(export.skipped.len(), 1);
        assert!(export.skipped[0].reason.contains("aborted"));
        let calls: Vec<&Exchange> = export.threads.iter().flat_map(|t| &t.exchanges).collect();
        let ids: Vec<&str> = calls.iter().map(|c| c.request_id.as_str()).collect();
        assert_eq!(ids, ["r1", "r3", "r4", "r5"]);
        let main = &export.threads[0];
        assert_eq!(main.session, "s1");
        assert_eq!(main.exchanges.len(), 2, "r3 continues r1");
        let r3 = &main.exchanges[1].request.messages;
        assert_eq!(
            r3.len(),
            2,
            "the tool result and the `!` command are new; the aborted turn is not"
        );
        assert!(matches!(r3[0].blocks[0], Block::ToolResult { .. }));
        assert_eq!(r3[1].blocks[0], Block::text("Ran `pwd`\n```\n/w\n```"));
        let r1 = &main.exchanges[0];
        assert_eq!(r1.response.usage.cache_read, 5);
        assert!(r1.request.system.is_some());
        assert!(matches!(
            r1.response.message.blocks[0],
            Block::ToolUse { .. }
        ));
    }

    #[test]
    fn a_branch_and_a_compaction_each_begin_their_own_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path(), &session_lines());
        let export = read(&path, &Noise::none()).unwrap();
        assert_eq!(export.threads.len(), 3);
        let branch = &export.threads[1].exchanges[0].request;
        assert_eq!(
            branch.messages.len(),
            4,
            "list, the call, its unanswered result, never mind"
        );
        let filler = &branch.messages[2];
        assert_eq!(filler.role, Role::User);
        assert!(format!("{filler:?}").contains("No result provided"));
        let compacted = &export.threads[2].exchanges[0].request;
        assert!(
            compacted.system.is_none(),
            "the system message was summarised away"
        );
        let summary = format!("{:?}", compacted.messages[0]);
        assert!(
            summary.contains("compacted into the following summary"),
            "{summary}"
        );
        assert!(summary.contains("listed"));
        assert_eq!(
            compacted.messages[1].blocks[0],
            Block::text("OK."),
            "the edit applies"
        );
        assert_eq!(compacted.messages.len(), 3);
    }

    #[test]
    fn a_pushed_call_is_assembled_from_its_stream_events_in_each_format() {
        let anthropic = pushed(&json!({"api": "anthropic-messages",
            "request": {"model": "m", "messages": [{"role": "user", "content": "hi"}]},
            "events": [
                {"type": "message_start", "message": {"id": "msg_1", "model": "m",
                    "role": "assistant", "content": [], "usage": {"input_tokens": 3}}},
                {"type": "content_block_start", "index": 0,
                    "content_block": {"type": "text", "text": ""}},
                {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "hello"}},
                {"type": "content_block_stop", "index": 0},
                {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 1}},
                {"type": "message_stop"}]}))
        .unwrap();
        assert_eq!(anthropic.format, Format::Anthropic);
        assert_eq!(anthropic.answer["content"][0]["text"], "hello");
        assert_eq!(anthropic.answer["stop_reason"], "end_turn");

        let openai = pushed(&json!({"api": "openai-completions",
            "request": {"model": "m", "messages": []},
            "events": [
                {"id": "c1", "model": "m", "choices": [{"index": 0,
                    "delta": {"role": "assistant", "content": "he"}}]},
                {"id": "c1", "model": "m", "choices": [{"index": 0,
                    "delta": {"content": "llo"}, "finish_reason": "stop"}]}]}))
        .unwrap();
        assert_eq!(openai.answer["choices"][0]["message"]["content"], "hello");

        let gemini = pushed(
            &json!({"api": "google-generative-ai", "request": {"contents": []},
            "events": [{"candidates": [{"content": {"role": "model",
                "parts": [{"text": "hello"}]}, "finishReason": "STOP"}]}]}),
        )
        .unwrap();
        assert_eq!(
            gemini.answer["candidates"][0]["content"]["parts"][0]["text"],
            "hello"
        );
    }

    #[test]
    fn a_pushed_call_without_what_it_needs_is_refused_saying_why() {
        let refused = |body: Value| pushed(&body).unwrap_err();
        assert!(refused(json!({"api": "bedrock-converse-stream"})).contains("bedrock"));
        assert!(refused(json!({"api": "openai-responses"})).contains("request"));
        assert!(
            refused(json!({"api": "openai-responses", "request": {}, "events": []}))
                .contains("stream events")
        );
        assert_eq!(format_of("openai-codex-responses"), Some(Format::Responses));
        assert_eq!(format_of("google-vertex"), Some(Format::Gemini));
    }

    #[test]
    fn a_directory_is_read_whole_and_a_missing_path_refused() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("--w--");
        std::fs::create_dir(&project).unwrap();
        file(&project, &session_lines());
        std::fs::write(project.join("notes.txt"), "not a session").unwrap();
        let export = read(dir.path(), &Noise::none()).unwrap();
        assert_eq!(export.threads.len(), 3);
        let err = read(&dir.path().join("gone"), &Noise::none()).unwrap_err();
        assert!(err.to_string().contains("gone"), "{err}");
    }
}
