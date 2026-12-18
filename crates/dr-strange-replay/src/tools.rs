//! Tool results: an MCP server's answer to a call, kept under the model's
//! answer that asked for it, so a replay can serve it without the tool.
//!
//! A `ToolResult` node holds the result exactly as the server returned it,
//! reached from the answer's `Msg` by a `CALLED` edge naming the run. The
//! answer's node is content-addressed, so a replayed run passes through the
//! same one and finds what the recorded run called there.
//!
//! A run recorded before tool calls were — or by an agent whose tools no proxy
//! saw — still holds each result as the `tool_result` the next request sent.
//! [`lookup`] falls back to that, as text, and says the result was derived.
//!
//! Each server's `initialize` and `tools/list` answers are kept too, so a
//! replay can stand in for a server it never starts.

use dr_strange_core::{
    Database, Dir, EdgeRecord, Error as StoreError, NodeRecord, PlaneHandle, PropDesc, PropValue,
};
use serde_json::{Value, json};

use crate::canon::{NodeKey, sorted_json};
use crate::error::Result;
use crate::fold::{NEXT, RunsPlane, open_or_create, props, s};
use crate::live::run_name;
use crate::lookup::Pin;
use crate::media::Media;

/// The edge from an answer to a tool result it called for.
pub const CALLED: &str = "CALLED";
const TOOL: &[&str] = &["ToolResult"];
const SERVER: &[&str] = &["McpServer"];

/// One `tools/call`, as an MCP client sent it.
#[derive(Debug, Clone, Copy)]
pub struct ToolCall<'a> {
    /// The server's name, as the agent's config gives it.
    pub server: &'a str,
    /// The tool.
    pub tool: &'a str,
    /// Its arguments.
    pub args: &'a Value,
}

/// Where a tool result was, or is to be, kept.
#[derive(Debug, Clone, Copy)]
pub struct At<'a> {
    /// The key of the model's answer that asked for the call.
    pub answer: &'a str,
    /// The run: the one recording, or the one a replay prefers.
    pub run: Option<&'a str>,
    /// The runs a pinned replay serves from; no other run's result is served.
    pub pin: Option<Pin<'a>>,
}

/// A result found for a call.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolHit {
    /// The `tools/call` result to serve.
    pub result: Value,
    /// The run it was recorded in.
    pub run: String,
    /// Whether it was read back from the conversation rather than recorded.
    pub derived: bool,
}

/// What a server answered a call with, and when.
#[derive(Debug, Clone, Copy)]
pub struct ToolAnswer<'a> {
    /// The `tools/call` result.
    pub result: &'a Value,
    /// When it was answered.
    pub when: &'a str,
}

/// Keeps `answered` as the answer to `call` under the answer `at` names;
/// `false` when the plane holds no such answer.
pub fn record(
    db: &Database,
    plane: &RunsPlane,
    at: At<'_>,
    call: ToolCall<'_>,
    answered: ToolAnswer<'_>,
) -> Result<bool> {
    let ToolAnswer { result, when } = answered;
    let handle = open_or_create(db, plane)?;
    let Some(answer) = handle.node_by_key(at.answer)? else {
        return Ok(false);
    };
    let args = sorted_json(call.args);
    let kept = result.to_string();
    let key = NodeKey::of("tool", &[at.answer, call.server, call.tool, &args, &kept]);
    let mut txn = handle.write()?;
    let node = match handle.node_by_key(key.as_str())? {
        Some(node) => node.id,
        None => {
            let error = result
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut p = props([
                ("server", s(call.server)),
                ("tool", s(call.tool)),
                ("args", s(&args)),
                ("result", s(&kept)),
            ]);
            p.insert("error".into(), PropDesc::new(PropValue::Bool(error)));
            txn.create_node_with_key(key.as_str(), TOOL, p)?
        }
    };
    let run = at.run.unwrap_or_default();
    txn.create_edge(
        answer.id,
        node,
        CALLED,
        props([("run", s(run)), ("at", s(when))]),
    )?;
    txn.commit()?;
    Ok(true)
}

/// The result to serve for `call` under the answer `at` names: one recorded
/// there, `at.run`'s first and otherwise the latest; else one derived from the
/// conversation; `None` when neither holds it. Under a pin, only the pinned
/// runs' results count.
pub fn lookup(
    db: &Database,
    plane: &RunsPlane,
    at: At<'_>,
    call: ToolCall<'_>,
) -> Result<Option<ToolHit>> {
    let Some(handle) = open(db, plane)? else {
        return Ok(None);
    };
    let Some(answer) = handle.node_by_key(at.answer)? else {
        return Ok(None);
    };
    if let Some(hit) = recorded(&handle, &answer, at, call)? {
        return Ok(Some(hit));
    }
    derived(&handle, &answer, at, call)
}

fn recorded(
    handle: &PlaneHandle<'_>,
    answer: &NodeRecord,
    at: At<'_>,
    call: ToolCall<'_>,
) -> Result<Option<ToolHit>> {
    let args = sorted_json(call.args);
    let mut found: Vec<(EdgeRecord, NodeRecord)> = Vec::new();
    for n in handle.neighbors(answer.id, Dir::Out, Some(CALLED))? {
        let (Some(edge), Some(node)) = (handle.edge(n.edge)?, handle.node(n.node)?) else {
            continue;
        };
        if text(&node.properties, "server") == call.server
            && text(&node.properties, "tool") == call.tool
            && text(&node.properties, "args") == args
            && admitted(at, &edge)
        {
            found.push((edge, node));
        }
    }
    let preferred = found
        .iter()
        .find(|(edge, _)| {
            at.run
                .is_some_and(|run| names(&text(&edge.properties, "run"), run))
        })
        .or_else(|| {
            found
                .iter()
                .max_by_key(|(edge, _)| text(&edge.properties, "at"))
        });
    Ok(preferred.and_then(|(edge, node)| {
        let result = serde_json::from_str(&text(&node.properties, "result")).ok()?;
        Some(ToolHit {
            result,
            run: run_name(&text(&edge.properties, "run")),
            derived: false,
        })
    }))
}

/// The `tool_result` the next message on a run's path gave the answer's
/// matching `tool_use`, as an MCP result: its text, then each picture, sound or file it carried.
fn derived(
    handle: &PlaneHandle<'_>,
    answer: &NodeRecord,
    at: At<'_>,
    call: ToolCall<'_>,
) -> Result<Option<ToolHit>> {
    let args = sorted_json(call.args);
    let blocks = blocks_of(answer);
    let calls: Vec<&str> = blocks
        .iter()
        .filter(|b| {
            b["type"] == "tool_use" && names_tool(b["name"].as_str().unwrap_or_default(), call)
        })
        .filter(|b| sorted_json(&b["input"]) == args)
        .filter_map(|b| b["call"].as_str())
        .collect();
    if calls.is_empty() {
        return Ok(None);
    }
    let mut next: Vec<(EdgeRecord, NodeRecord)> = Vec::new();
    for n in handle.neighbors(answer.id, Dir::Out, Some(NEXT))? {
        if let (Some(edge), Some(node)) = (handle.edge(n.edge)?, handle.node(n.node)?)
            && admitted(at, &edge)
        {
            next.push((edge, node));
        }
    }
    let prefer = |edge: &EdgeRecord| {
        at.run
            .is_some_and(|run| names(&text(&edge.properties, "run"), run))
    };
    next.sort_by_key(|(edge, _)| !prefer(edge));
    for (edge, node) in &next {
        let answered = blocks_of(node).into_iter().find(|b| {
            b["type"] == "tool_result" && b["call"].as_str().is_some_and(|c| calls.contains(&c))
        });
        if let Some(b) = answered {
            let said = b["content"].as_str().unwrap_or_default();
            let error = b["error"].as_bool().unwrap_or(false);
            let media: Vec<Value> = b["media"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Media::stored)
                .map(|m| m.to_mcp())
                .collect();
            let mut content = Vec::new();
            if !said.is_empty() || media.is_empty() {
                content.push(json!({"type": "text", "text": said}));
            }
            content.extend(media);
            return Ok(Some(ToolHit {
                result: json!({"content": content, "isError": error}),
                run: run_name(&text(&edge.properties, "run")),
                derived: true,
            }));
        }
    }
    Ok(None)
}

/// Whether the name an agent gave the model for a tool is `call`'s: the tool
/// itself, or it prefixed with the server (`mcp__fs__read`, `fs_read`, `fs.read`).
pub fn names_tool(name: &str, call: ToolCall<'_>) -> bool {
    if name == call.tool {
        return true;
    }
    let Some(prefix) = name.strip_suffix(call.tool) else {
        return false;
    };
    prefix.ends_with(['_', '.', '-', '/']) && prefix.contains(call.server)
}

/// Keeps a server's `initialize` result and its `tools/list` result.
pub fn record_server(
    db: &Database,
    plane: &RunsPlane,
    server: &str,
    initialize: &Value,
    tools: &Value,
) -> Result<()> {
    let handle = open_or_create(db, plane)?;
    let key = NodeKey::named("mcp", server);
    let mut txn = handle.write()?;
    let entries = [
        ("initialize", initialize.to_string()),
        ("tools", tools.to_string()),
    ];
    match handle.node_by_key(key.as_str())? {
        Some(node) => {
            for (k, v) in entries {
                txn.set_prop(node.id, k, PropDesc::new(s(&v)))?;
            }
        }
        None => {
            let mut p = props([("server", s(server))]);
            for (k, v) in entries {
                p.insert(k.into(), PropDesc::new(s(&v)));
            }
            txn.create_node_with_key(key.as_str(), SERVER, p)?;
        }
    }
    txn.commit()?;
    Ok(())
}

/// A server's kept `initialize` and `tools/list` results.
pub fn server(db: &Database, plane: &RunsPlane, server: &str) -> Result<Option<(Value, Value)>> {
    let Some(handle) = open(db, plane)? else {
        return Ok(None);
    };
    let Some(node) = handle.node_by_key(NodeKey::named("mcp", server).as_str())? else {
        return Ok(None);
    };
    let parse = |k| serde_json::from_str(&text(&node.properties, k)).ok();
    Ok(parse("initialize").zip(parse("tools")))
}

fn blocks_of(node: &NodeRecord) -> Vec<Value> {
    match serde_json::from_str(&text(&node.properties, "content")) {
        Ok(Value::Array(blocks)) => blocks,
        _ => Vec::new(),
    }
}

fn text(props: &dr_strange_core::Properties, key: &str) -> String {
    match props.get(key).map(|p| &p.value) {
        Some(PropValue::Str(v)) => v.clone(),
        _ => String::new(),
    }
}

/// Whether the run keyed `key` is the one `run` names, by key or name.
fn names(key: &str, run: &str) -> bool {
    Pin::Run(run).admits(key)
}

/// Whether a recording on `edge` may be served under `at`'s pin.
fn admitted(at: At<'_>, edge: &EdgeRecord) -> bool {
    at.pin
        .is_none_or(|pin| pin.admits(&text(&edge.properties, "run")))
}

fn open<'a>(db: &'a Database, plane: &RunsPlane) -> Result<Option<PlaneHandle<'a>>> {
    match db.plane(plane.as_str()) {
        Ok(handle) => Ok(Some(handle)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::CallIds;
    use crate::fold::Source;
    use crate::live::{Call, Format, Recorder, Served, append};
    use crate::noise::Noise;
    use crate::openai;
    use crate::rev::Stamper;
    use crate::sig::Signatures;

    fn asked() -> Value {
        json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1",
            "type": "function", "function": {"name": "mcp__fs__read", "arguments": "{\"path\":\"a\"}"}}]})
    }

    /// One call of the run `name`, answered with `answer`; returns the answer's key.
    fn append_call(db: &Database, name: &str, convo: Value, answer: Value) -> String {
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let request =
            openai::request(&json!({"model": "m", "messages": convo}), &mut ids, &noise).unwrap();
        let raw = json!({"model": "m", "choices": [{"finish_reason": "stop", "message": answer}]});
        let response = openai::response(&raw, &mut ids, &noise).unwrap();
        let plane = RunsPlane::of("agent");
        let rec = Recorder {
            plane: &plane,
            source: Source::PROXY,
            declared: Some(name),
            signatures: Signatures::none_ref(),
            rules: None,
            stamp: &Stamper::NONE,
        };
        let raw = raw.to_string();
        let at = format!("2026-12-12T00:00:0{}Z", convo.as_array().unwrap().len());
        let call = Call {
            format: Format::OpenAi,
            request: &request,
            response: &response,
            raw: Some(&raw),
            request_id: &at,
            at: &at,
            served: Served::Live,
            replayed_from: None,
            wire: Default::default(),
        };
        append(db, &rec, &call).unwrap().answer
    }

    /// A run that asked for `read` and was told `told`; returns the asking answer's key.
    fn run_told(db: &Database, name: &str, told: &str) -> String {
        run_shown(db, name, &json!(told))
    }

    /// A run that asked for `read` and was answered with the content `told`.
    fn run_shown(db: &Database, name: &str, told: &Value) -> String {
        let first = json!([{"role": "user", "content": "read a"}]);
        let answer = append_call(db, name, first, asked());
        let convo = json!([{"role": "user", "content": "read a"}, asked(),
            {"role": "tool", "tool_call_id": "call_1", "content": told}]);
        append_call(
            db,
            name,
            convo,
            json!({"role": "assistant", "content": "done"}),
        );
        answer
    }

    fn read(args: &Value) -> ToolCall<'_> {
        ToolCall {
            server: "fs",
            tool: "read",
            args,
        }
    }

    #[test]
    fn a_derived_result_serves_the_pictures_it_carried_as_pictures() {
        let db = Database::in_memory().unwrap();
        let told = json!([{"type": "text", "text": "the screen"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]);
        let answer = run_shown(&db, "one", &told);
        let at = At {
            answer: &answer,
            run: None,
            pin: None,
        };
        let args = json!({"path": "a"});
        let hit = lookup(&db, &RunsPlane::of("agent"), at, read(&args))
            .unwrap()
            .unwrap();
        assert_eq!(
            hit.result["content"],
            json!([{"type": "text", "text": "the screen"},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"}])
        );
        let only =
            json!([{"type": "image_url", "image_url": {"url": "data:image/png;base64,BBBB"}}]);
        let answer = run_shown(&db, "two", &only);
        let at = At {
            answer: &answer,
            run: Some("two"),
            pin: None,
        };
        let hit = lookup(&db, &RunsPlane::of("agent"), at, read(&args))
            .unwrap()
            .unwrap();
        assert_eq!(
            hit.result["content"][0]["type"], "image",
            "no empty text precedes it"
        );
    }

    #[test]
    fn a_result_is_derived_from_the_conversation_when_none_was_recorded() {
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("agent");
        let args = json!({"path": "a"});
        assert_eq!(
            lookup(
                &db,
                &plane,
                At {
                    answer: "msg:x",
                    run: None,
                    pin: None,
                },
                read(&args)
            )
            .unwrap(),
            None
        );
        let answer = run_told(&db, "one", "A!");
        let at = At {
            answer: &answer,
            run: None,
            pin: None,
        };
        let hit = lookup(&db, &plane, at, read(&args)).unwrap().unwrap();
        assert!(hit.derived);
        assert_eq!(hit.run, "one");
        assert_eq!(hit.result["content"][0]["text"], "A!");
        let other = json!({"path": "b"});
        assert_eq!(
            lookup(&db, &plane, at, read(&other)).unwrap(),
            None,
            "other arguments"
        );
        let elsewhere = ToolCall {
            server: "web",
            tool: "read",
            args: &args,
        };
        assert_eq!(
            lookup(&db, &plane, at, elsewhere).unwrap(),
            None,
            "another server's tool"
        );
    }

    #[test]
    fn a_recorded_result_is_served_as_kept_and_the_preferred_run_s_first() {
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("agent");
        let args = json!({"path": "a"});
        let answer = run_told(&db, "one", "A!");
        run_told(&db, "two", "A, later");
        let kept = |run, text: &str, when| {
            let result =
                json!({"content": [{"type": "text", "text": text}], "structuredContent": {"n": 1}});
            let at = At {
                answer: &answer,
                run: Some(run),
                pin: None,
            };
            record(
                &db,
                &plane,
                at,
                read(&args),
                ToolAnswer {
                    result: &result,
                    when,
                },
            )
            .unwrap()
        };
        assert!(kept("run:proxy:one", "first", "2026-12-12T01:00:00Z"));
        assert!(kept("run:proxy:two", "second", "2026-12-12T02:00:00Z"));
        let get = |run| {
            lookup(
                &db,
                &plane,
                At {
                    answer: &answer,
                    run,
                    pin: None,
                },
                read(&args),
            )
            .unwrap()
            .unwrap()
        };
        let one = get(Some("one"));
        assert_eq!((one.derived, one.run.as_str()), (false, "one"));
        assert_eq!(one.result["content"][0]["text"], "first");
        assert_eq!(one.result["structuredContent"]["n"], 1, "kept whole");
        assert_eq!(
            get(None).result["content"][0]["text"],
            "second",
            "the latest"
        );
        let missing = At {
            answer: "msg:none",
            run: None,
            pin: None,
        };
        let result = json!({});
        assert!(
            !record(
                &db,
                &plane,
                missing,
                read(&args),
                ToolAnswer {
                    result: &result,
                    when: ""
                }
            )
            .unwrap()
        );
    }

    #[test]
    fn under_a_pin_only_the_pinned_runs_results_are_served_recorded_or_derived() {
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("agent");
        let args = json!({"path": "a"});
        let answer = run_told(&db, "base", "A!");
        run_told(&db, "other", "A, elsewhere");
        let result = json!({"content": [{"type": "text", "text": "kept"}]});
        record(
            &db,
            &plane,
            At {
                answer: &answer,
                run: Some("run:proxy:other"),
                pin: None,
            },
            read(&args),
            ToolAnswer {
                result: &result,
                when: "2026-12-12T01:00:00Z",
            },
        )
        .unwrap();
        let get = |pin| {
            lookup(
                &db,
                &plane,
                At {
                    answer: &answer,
                    run: None,
                    pin,
                },
                read(&args),
            )
            .unwrap()
        };
        let unpinned = get(None).unwrap();
        assert_eq!((unpinned.run.as_str(), unpinned.derived), ("other", false));
        let pinned = get(Some(Pin::Prefix("bas"))).unwrap();
        assert_eq!((pinned.run.as_str(), pinned.derived), ("base", true));
        assert_eq!(pinned.result["content"][0]["text"], "A!");
        assert_eq!(get(Some(Pin::Run("absent"))), None, "no other run's result");
    }

    #[test]
    fn a_tool_is_named_bare_or_prefixed_by_its_server() {
        let args = json!({});
        let call = ToolCall {
            server: "fs",
            tool: "read",
            args: &args,
        };
        for name in ["read", "mcp__fs__read", "fs_read", "fs.read"] {
            assert!(names_tool(name, call), "{name}");
        }
        for name in ["reread", "mcp__web__read", "fsread", "write"] {
            assert!(!names_tool(name, call), "{name}");
        }
    }

    #[test]
    fn a_server_s_handshake_is_kept_and_replaced() {
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("agent");
        assert_eq!(server(&db, &plane, "fs").unwrap(), None);
        record_server(&db, &plane, "fs", &json!({"v": 1}), &json!({"tools": []})).unwrap();
        record_server(&db, &plane, "fs", &json!({"v": 2}), &json!({"tools": [1]})).unwrap();
        let (init, tools) = server(&db, &plane, "fs").unwrap().unwrap();
        assert_eq!(
            (init["v"].as_i64(), tools["tools"][0].as_i64()),
            (Some(2), Some(1))
        );
    }
}
