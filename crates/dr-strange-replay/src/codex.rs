//! Codex's rollout-trace bundles, as `CODEX_ROLLOUT_TRACE_ROOT=<dir>` writes them.
//!
//! A bundle is a directory: `manifest.json`, `trace.jsonl` (ordered raw events)
//! and `payloads/*.json`. Each model call is an `inference_started` event naming
//! its request payload — the Responses body as sent, whole, since Codex does not
//! thread — and an `inference_completed` naming its response payload: the
//! response id, the upstream request id, the token usage and the output items.
//! A call that failed or was cancelled has no answer and is skipped, as is one
//! whose payload cannot be read. A Codex thread is one conversation; a spawned
//! agent runs in a thread of its own.

use std::path::{Path, PathBuf};

use ahash::AHashMap;
use dr_strange_core::time::epoch_ms_to_rfc3339;
use serde_json::{Value, json};

use crate::canon::CallIds;
use crate::claude_code::{Exchange, Export, Skipped, Thread};
use crate::error::{Error, Result};
use crate::noise::Noise;
use crate::responses;

/// Reads every bundle at `dir`: the directory itself when it is one, else each
/// bundle directly inside it, as `CODEX_ROLLOUT_TRACE_ROOT` holds them.
pub fn read(dir: &Path, noise: &Noise) -> Result<Export> {
    let mut export = Export {
        rules: noise.fingerprint(),
        ..Export::default()
    };
    for bundle in bundles(dir)? {
        bundle_into(&bundle, noise, &mut export)?;
    }
    Ok(export)
}

fn bundles(dir: &Path) -> Result<Vec<PathBuf>> {
    if dir.join("manifest.json").is_file() {
        return Ok(vec![dir.to_path_buf()]);
    }
    let io = |source| Error::Io {
        path: dir.to_path_buf(),
        source,
    };
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(io)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("manifest.json").is_file())
        .collect();
    found.sort();
    if found.is_empty() {
        return Err(Error::Malformed {
            format: FORMAT,
            what: format!("{} holds no bundle (no manifest.json)", dir.display()),
        });
    }
    Ok(found)
}

const FORMAT: &str = "Codex rollout trace";

/// A call begun and not yet answered.
struct Started {
    thread: String,
    model: Option<String>,
    request: String,
}

fn bundle_into(dir: &Path, noise: &Noise, export: &mut Export) -> Result<()> {
    let path = dir.join("trace.jsonl");
    let text = std::fs::read_to_string(&path).map_err(|source| Error::Io {
        path: path.clone(),
        source,
    })?;
    let mut started: AHashMap<String, Started> = AHashMap::new();
    let mut threads: AHashMap<String, (usize, CallIds)> = AHashMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let event: Value = serde_json::from_str(line).map_err(|source| Error::Json {
            path: path.clone(),
            source,
        })?;
        let payload = &event["payload"];
        let call = str_at(payload, "inference_call_id");
        match payload.get("type").and_then(Value::as_str) {
            Some("inference_started") => {
                let Some(request) = payload["request_payload"]["path"].as_str() else {
                    continue;
                };
                started.insert(
                    call,
                    Started {
                        thread: [payload, &event]
                            .iter()
                            .map(|v| str_at(v, "thread_id"))
                            .find(|t| !t.is_empty())
                            .unwrap_or_default(),
                        model: payload.get("model").and_then(Value::as_str).map(Into::into),
                        request: request.to_string(),
                    },
                );
            }
            Some(kind @ ("inference_failed" | "inference_cancelled")) => {
                started.remove(&call);
                export.skipped.push(Skipped {
                    request_id: upstream(payload, &call),
                    reason: kind.trim_start_matches("inference_").to_string(),
                });
            }
            Some("inference_completed") => {
                let Some(begun) = started.remove(&call) else {
                    export.skipped.push(Skipped {
                        request_id: upstream(payload, &call),
                        reason: "completed, but never started in this bundle".into(),
                    });
                    continue;
                };
                let at = epoch_ms_to_rfc3339(event["wall_time_unix_ms"].as_i64().unwrap_or(0));
                let answer = payload["response_payload"]["path"].as_str().unwrap_or("");
                let (slot, ids) = threads.entry(begun.thread.clone()).or_insert_with(|| {
                    export.threads.push(Thread {
                        session: begun.thread.clone(),
                        exchanges: Vec::new(),
                    });
                    (export.threads.len() - 1, CallIds::default())
                });
                match exchange(dir, &begun, answer, &at, ids, noise) {
                    Ok(ex) => export.threads[*slot].exchanges.push(ex),
                    Err(reason) => export.skipped.push(Skipped {
                        request_id: upstream(payload, &call),
                        reason,
                    }),
                }
            }
            _ => {}
        }
    }
    export.threads.retain(|t| !t.exchanges.is_empty());
    Ok(())
}

fn exchange(
    dir: &Path,
    begun: &Started,
    answer: &str,
    at: &str,
    ids: &mut CallIds,
    noise: &Noise,
) -> std::result::Result<Exchange, String> {
    let request =
        responses::request(&body(dir, &begun.request)?, ids, noise).map_err(|e| e.to_string())?;
    let out = body(dir, answer)?;
    let usage = &out["token_usage"];
    let wire = json!({
        "id": out["response_id"],
        "output": out.get("output_items").cloned().unwrap_or(json!([])),
        "usage": {
            "input_tokens": usage["input_tokens"],
            "output_tokens": usage["output_tokens"],
            "input_tokens_details": {"cached_tokens": usage["cached_input_tokens"]},
        },
    });
    let mut response = responses::response(&wire, ids, noise).map_err(|e| e.to_string())?;
    response.model = response.model.or_else(|| begun.model.clone());
    Ok(Exchange {
        at: at.to_string(),
        request_id: str_at(&out, "upstream_request_id"),
        message_id: str_at(&out, "response_id"),
        request,
        response,
    })
}

fn body(dir: &Path, file: &str) -> std::result::Result<Value, String> {
    let path = dir.join(file);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The upstream request id an event names, else the call's own id.
fn upstream(payload: &Value, call: &str) -> String {
    Some(str_at(payload, "upstream_request_id"))
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| call.to_string())
}

fn str_at(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::{Block, Role};

    /// Writes a bundle shaped as Codex 0.170.0 writes one: one thread, a
    /// failed attempt, then a call with a tool and the call that answers it.
    fn bundle(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("payloads")).unwrap();
        std::fs::write(dir.join("manifest.json"), r#"{"schema_version": 2}"#).unwrap();
        let tools = json!({"type": "additional_tools", "role": "developer", "id": "t",
            "tools": [{"type": "namespace", "name": "functions"}]});
        let rules = json!({"type": "message", "role": "developer",
            "content": [{"type": "input_text", "text": "be careful"}]});
        let task = json!({"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "count the lines"}]});
        let call = json!({"type": "function_call", "call_id": "call_1",
            "name": "exec_command", "arguments": "{\"cmd\":\"wc -l notes.txt\"}"});
        let payloads = [
            json!({"model": "m", "stream": true, "store": false,
                "input": [tools, rules, task, {"type": "configuration_update", "reasoning": "{}"}]}),
            json!({"model": "m", "stream": true, "input": [tools, rules, task]}),
            json!({"response_id": "resp_1", "upstream_request_id": "req_1",
                "token_usage": {"input_tokens": 100, "cached_input_tokens": 60,
                    "output_tokens": 9, "reasoning_output_tokens": 4, "total_tokens": 109},
                "output_items": [{"type": "reasoning", "summary": []}, call]}),
            json!({"model": "m", "stream": true, "input": [tools, rules, task, call,
                {"type": "function_call_output", "call_id": "call_1", "output": "2 notes.txt"}]}),
            json!({"response_id": "resp_2", "upstream_request_id": "req_2",
                "token_usage": {"input_tokens": 120, "cached_input_tokens": 100,
                    "output_tokens": 5},
                "output_items": [{"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": "Two lines."}]}]}),
        ];
        for (n, p) in payloads.iter().enumerate() {
            std::fs::write(dir.join(format!("payloads/{}.json", n + 1)), p.to_string()).unwrap();
        }
        let started = |seq: u64, call: &str, request: u64| {
            json!({"seq": seq, "wall_time_unix_ms": 1_796_915_520_000_u64 + seq * 1000,
                "thread_id": "th_1", "payload": {"type": "inference_started",
                "inference_call_id": call, "thread_id": "th_1", "model": "m",
                "provider_name": "OpenAI", "request_payload": {"raw_payload_id": "x",
                "kind": {"type": "inference_request"}, "path": format!("payloads/{request}.json")}}})
        };
        let completed = |seq: u64, call: &str, response: u64| {
            json!({"seq": seq, "wall_time_unix_ms": 1_796_915_520_000_u64 + seq * 1000,
                "payload": {"type": "inference_completed", "inference_call_id": call,
                "response_payload": {"path": format!("payloads/{response}.json")}}})
        };
        let events = [
            json!({"seq": 1, "payload": {"type": "rollout_started"}}),
            started(2, "a", 1),
            json!({"seq": 3, "payload": {"type": "inference_failed", "inference_call_id": "a",
                "upstream_request_id": "req_0", "error": "http 401"}}),
            started(4, "b", 2),
            completed(5, "b", 3),
            started(6, "c", 4),
            completed(7, "c", 5),
            completed(8, "z", 5),
        ];
        let lines: Vec<String> = events.iter().map(Value::to_string).collect();
        std::fs::write(dir.join("trace.jsonl"), lines.join("\n")).unwrap();
        dir
    }

    #[test]
    fn a_bundle_reads_as_one_conversation_with_failed_calls_skipped() {
        let root = tempfile::tempdir().unwrap();
        let dir = bundle(root.path(), "trace-1");
        let export = read(&dir, &Noise::none()).unwrap();
        assert_eq!(export.threads.len(), 1);
        let thread = &export.threads[0];
        assert_eq!(thread.session, "th_1");
        assert_eq!(thread.exchanges.len(), 2);
        let first = &thread.exchanges[0];
        assert_eq!(first.request_id, "req_1");
        assert_eq!(first.message_id, "resp_1");
        assert_eq!(first.at, "2026-12-10T15:12:05Z");
        assert_eq!(first.request.tools.len(), 1);
        assert_eq!(first.request.messages.len(), 1);
        assert_eq!(first.response.model.as_deref(), Some("m"));
        assert_eq!(first.response.usage.input, 40);
        assert!(matches!(
            first.response.message.blocks[0],
            Block::ToolUse { .. }
        ));
        let second = &thread.exchanges[1];
        assert_eq!(
            second.request.messages[1], first.response.message,
            "the answer and the next request's copy of it are one message"
        );
        assert_eq!(second.request.messages[2].role, Role::Tool);
        assert_eq!(
            export.skipped,
            [
                Skipped {
                    request_id: "req_0".into(),
                    reason: "failed".into()
                },
                Skipped {
                    request_id: "z".into(),
                    reason: "completed, but never started in this bundle".into()
                },
            ]
        );
    }

    #[test]
    fn a_trace_root_reads_every_bundle_in_it() {
        let root = tempfile::tempdir().unwrap();
        bundle(root.path(), "trace-1");
        bundle(root.path(), "trace-2");
        std::fs::create_dir(root.path().join("not-a-bundle")).unwrap();
        let export = read(root.path(), &Noise::none()).unwrap();
        assert_eq!(export.threads.len(), 2);
    }

    #[test]
    fn a_missing_payload_skips_its_call_and_an_empty_root_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let dir = bundle(root.path(), "trace-1");
        std::fs::remove_file(dir.join("payloads/5.json")).unwrap();
        let export = read(&dir, &Noise::none()).unwrap();
        assert_eq!(export.threads[0].exchanges.len(), 1);
        assert!(
            export
                .skipped
                .iter()
                .any(|s| s.request_id == "c" || s.reason.contains("5.json"))
        );
        let empty = tempfile::tempdir().unwrap();
        let err = read(empty.path(), &Noise::none()).unwrap_err().to_string();
        assert!(err.contains("no bundle"), "{err}");
    }
}
