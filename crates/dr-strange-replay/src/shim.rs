//! The stdio MCP shim's logic: what one message between an agent and its tool
//! server becomes, with no process or network of its own.
//!
//! The shim stands where the agent's config named a server's command. Every
//! message passes through unread except three: a `tools/call`, which `drsg
//! serve`'s tool route decides (serve a recorded result, forward it, or
//! refuse it); a forwarded call's result, which is told to the route; and the
//! handshake (`initialize`, `tools/list`), which is kept so a replay can stand
//! in for the server.
//!
//! Standing in ([`Shim::new`]'s `stand_in`), the shim answers the handshake
//! from what was kept and starts the server only when a message needs it —
//! a call with no recorded result — first replaying the agent's `initialize`
//! to it, so the server sees the session it would have.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ahash::{AHashMap, AHashSet};
use serde_json::{Value, json};

/// The `id` the shim gives the `initialize` it replays to a server it starts late.
pub const SHIM_INIT: &str = "drsg-shim-initialize";
/// The JSON-RPC error code a refused call is answered with.
pub const REFUSED: i64 = -32000;

/// `drsg serve`'s tool route, as the shim reaches it.
pub trait Route {
    /// Sends one op, returning the route's answer or why there is none.
    fn op(&self, body: Value) -> Result<Value, String>;
}

/// What a message becomes.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Write this to the agent.
    Agent(Value),
    /// Write this to the server.
    Server(Value),
    /// Start the server, before the effects that follow.
    Start,
    /// Tell the operator this, on standard error.
    Note(String),
}

/// A call forwarded to the server, waiting for its result.
struct Pending {
    tool: String,
    args: Value,
    ticket: Option<Value>,
}

/// The shim's state over one session.
pub struct Shim<'a> {
    route: &'a dyn Route,
    stand_in: bool,
    started: bool,
    initialize: Option<Value>,
    initialized: Option<Value>,
    starting: bool,
    held: Vec<Value>,
    pending: AHashMap<String, Pending>,
    lists: AHashSet<String>,
    inits: AHashSet<String>,
    session: String,
}

/// An id no other shim session on this machine shares.
fn session_id() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    format!("{:x}-{nanos:x}-{n:x}", std::process::id())
}

impl<'a> Shim<'a> {
    /// A shim asking `route`; `stand_in` answers the handshake from the plane
    /// and starts the server only when needed.
    pub fn new(route: &'a dyn Route, stand_in: bool) -> Self {
        Self {
            route,
            stand_in,
            started: false,
            initialize: None,
            initialized: None,
            starting: false,
            held: Vec::new(),
            pending: AHashMap::new(),
            lists: AHashSet::new(),
            inits: AHashSet::new(),
            session: session_id(),
        }
    }

    /// Whether the server has been started.
    pub fn started(&self) -> bool {
        self.started
    }

    /// A message from the agent.
    pub fn from_agent(&mut self, msg: Value) -> Vec<Effect> {
        let id = msg.get("id").cloned();
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        match (method.as_deref(), id) {
            (Some("tools/call"), Some(id)) => self.call(msg, &id),
            (Some("initialize"), Some(id)) => {
                self.initialize = Some(msg.clone());
                if self.stand_in
                    && let Some(kept) = self.handshake()
                {
                    return vec![Effect::Agent(reply(&id, kept["initialize"].clone()))];
                }
                self.inits.insert(id.to_string());
                self.send(msg)
            }
            (Some("notifications/initialized"), _) if !self.started => Vec::new(),
            (Some("tools/list"), Some(id)) => {
                if !self.started
                    && self.stand_in
                    && let Some(kept) = self.handshake()
                {
                    return vec![Effect::Agent(reply(&id, kept["tools"].clone()))];
                }
                self.lists.insert(id.to_string());
                self.send(msg)
            }
            (Some("ping"), Some(id)) if !self.started => vec![Effect::Agent(reply(&id, json!({})))],
            _ => self.send(msg),
        }
    }

    /// A message from the server.
    pub fn from_server(&mut self, msg: Value) -> Vec<Effect> {
        let Some(id) = msg.get("id").filter(|_| msg.get("method").is_none()) else {
            return vec![Effect::Agent(msg)];
        };
        let key = id.to_string();
        let mut out = Vec::new();
        if id.as_str() == Some(SHIM_INIT) {
            self.starting = false;
            self.initialized = msg.get("result").cloned();
            out.push(Effect::Server(
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            ));
            for held in std::mem::take(&mut self.held) {
                out.extend(self.send(held));
            }
            return out;
        }
        if self.inits.remove(&key) {
            self.initialized = msg.get("result").cloned();
        }
        if self.lists.remove(&key)
            && let (Some(initialize), Some(tools)) = (&self.initialized, msg.get("result"))
        {
            let op = json!({"op": "server", "initialize": initialize, "tools": tools});
            out.extend(self.ask(op).err().map(Effect::Note));
        }
        if let Some(call) = self.pending.remove(&key)
            && let (Some(ticket), Some(result)) = (call.ticket, msg.get("result"))
        {
            let op = json!({"op": "result", "ticket": ticket, "tool": call.tool,
                "arguments": call.args, "result": result});
            out.extend(self.ask(op).err().map(Effect::Note));
        }
        out.push(Effect::Agent(msg));
        out
    }

    fn call(&mut self, msg: Value, id: &Value) -> Vec<Effect> {
        let tool = msg["params"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let args = msg["params"]
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let decided = self.ask(json!({"op": "call", "tool": tool, "arguments": args,
            "session": self.session}));
        let mut out = Vec::new();
        let ticket = match decided {
            Ok(d) => match d["action"].as_str() {
                Some("serve") => return vec![Effect::Agent(reply(id, d["result"].clone()))],
                Some("refuse") => {
                    let why = d["why"].as_str().unwrap_or("refused").to_string();
                    return vec![Effect::Agent(refusal(id, &why))];
                }
                _ => d.get("ticket").cloned(),
            },
            Err(why) => {
                out.push(Effect::Note(format!(
                    "the tool route did not answer; `{tool}` runs unrecorded: {why}"
                )));
                None
            }
        };
        self.pending
            .insert(id.to_string(), Pending { tool, args, ticket });
        out.extend(self.send(msg));
        out
    }

    /// Sends `msg` to the server, starting it first — and replaying the
    /// agent's `initialize` — when it has not been.
    fn send(&mut self, msg: Value) -> Vec<Effect> {
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            out.push(Effect::Start);
            let is_initialize = msg.get("method").and_then(Value::as_str) == Some("initialize");
            if let Some(init) = self.initialize.clone().filter(|_| !is_initialize) {
                let mut replayed = init;
                replayed["id"] = json!(SHIM_INIT);
                out.push(Effect::Server(replayed));
                self.starting = true;
            }
        }
        if self.starting {
            self.held.push(msg);
        } else {
            out.push(Effect::Server(msg));
        }
        out
    }

    fn handshake(&self) -> Option<Value> {
        self.ask(json!({"op": "handshake"}))
            .ok()
            .filter(|kept| !kept.is_null())
    }

    fn ask(&self, op: Value) -> Result<Value, String> {
        self.route.op(op)
    }
}

fn reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn refusal(id: &Value, why: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": REFUSED, "message": why}})
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A route that answers each op by its name, and keeps what it was sent.
    struct Script {
        call: Value,
        handshake: Value,
        sent: RefCell<Vec<Value>>,
    }

    impl Script {
        fn new(call: Value, handshake: Value) -> Self {
            Self {
                call,
                handshake,
                sent: RefCell::new(Vec::new()),
            }
        }

        fn ops(&self, name: &str) -> Vec<Value> {
            self.sent
                .borrow()
                .iter()
                .filter(|op| op["op"] == name)
                .cloned()
                .collect()
        }
    }

    impl Route for Script {
        fn op(&self, body: Value) -> Result<Value, String> {
            self.sent.borrow_mut().push(body.clone());
            match body["op"].as_str() {
                Some("call") if self.call.is_null() => Err("down".into()),
                Some("call") => Ok(self.call.clone()),
                Some("handshake") => Ok(self.handshake.clone()),
                _ => Ok(json!({"recorded": true})),
            }
        }
    }

    fn rpc(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    fn read(id: i64) -> Value {
        rpc(
            id,
            "tools/call",
            json!({"name": "read", "arguments": {"path": "a"}}),
        )
    }

    fn answered(id: Value, result: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "result": result})
    }

    fn kept() -> Value {
        json!({"initialize": {"serverInfo": {"name": "fs"}}, "tools": {"tools": [{"name": "read"}]}})
    }

    #[test]
    fn recording_passes_everything_through_and_tells_the_route_what_ran() {
        let route = Script::new(
            json!({"action": "forward", "ticket": {"answer": "msg:a", "run": "r"}}),
            Value::Null,
        );
        let mut shim = Shim::new(&route, false);
        let init = rpc(1, "initialize", json!({}));
        assert_eq!(
            shim.from_agent(init.clone()),
            vec![Effect::Start, Effect::Server(init)]
        );
        assert!(shim.started());
        let up = answered(json!(1), json!({"serverInfo": {}}));
        assert_eq!(shim.from_server(up.clone()), vec![Effect::Agent(up)]);
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert_eq!(shim.from_agent(note.clone()), vec![Effect::Server(note)]);
        shim.from_agent(rpc(2, "tools/list", json!({})));
        shim.from_server(answered(json!(2), json!({"tools": []})));
        assert_eq!(
            route.ops("server")[0]["initialize"]["serverInfo"],
            json!({})
        );
        assert_eq!(shim.from_agent(read(3)), vec![Effect::Server(read(3))]);
        let result = json!({"content": [{"type": "text", "text": "A!"}]});
        let done = answered(json!(3), result.clone());
        assert_eq!(shim.from_server(done.clone()), vec![Effect::Agent(done)]);
        let told = &route.ops("result")[0];
        assert_eq!(
            (&told["result"], &told["ticket"]["answer"]),
            (&result, &json!("msg:a"))
        );
        let asks = json!({"jsonrpc": "2.0", "id": "s1", "method": "roots/list"});
        assert_eq!(
            shim.from_server(asks.clone()),
            vec![Effect::Agent(asks)],
            "a server's request passes"
        );
    }

    #[test]
    fn standing_in_answers_the_handshake_and_a_recorded_call_without_a_server() {
        let served =
            json!({"action": "serve", "result": {"content": [{"type": "text", "text": "A!"}]}});
        let route = Script::new(served, kept());
        let mut shim = Shim::new(&route, true);
        let up = shim.from_agent(rpc(1, "initialize", json!({"clientInfo": {}})));
        assert_eq!(
            up,
            vec![Effect::Agent(answered(
                json!(1),
                kept()["initialize"].clone()
            ))]
        );
        assert!(
            shim.from_agent(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .is_empty()
        );
        let tools = shim.from_agent(rpc(2, "tools/list", json!({})));
        assert_eq!(
            tools,
            vec![Effect::Agent(answered(json!(2), kept()["tools"].clone()))]
        );
        assert_eq!(
            shim.from_agent(rpc(3, "ping", json!({}))),
            vec![Effect::Agent(answered(json!(3), json!({})))]
        );
        let out = shim.from_agent(read(4));
        assert_eq!(out[0], Effect::Agent(answered(json!(4), served_result())));
        assert!(!shim.started(), "no server was needed");
    }

    fn served_result() -> Value {
        json!({"content": [{"type": "text", "text": "A!"}]})
    }

    #[test]
    fn a_miss_starts_the_server_late_with_the_agent_s_initialize_first() {
        let route = Script::new(
            json!({"action": "forward", "ticket": {"answer": "msg:a", "run": "r"}}),
            kept(),
        );
        let mut shim = Shim::new(&route, true);
        shim.from_agent(rpc(
            1,
            "initialize",
            json!({"clientInfo": {"name": "agent"}}),
        ));
        let out = shim.from_agent(read(2));
        assert_eq!(out[0], Effect::Start);
        let Effect::Server(replayed) = &out[1] else {
            panic!("{out:?}")
        };
        assert_eq!(
            (
                replayed["id"].as_str(),
                &replayed["params"]["clientInfo"]["name"]
            ),
            (Some(SHIM_INIT), &json!("agent"))
        );
        assert_eq!(out.len(), 2, "the call waits for the server to be up");
        let up = shim.from_server(answered(json!(SHIM_INIT), json!({"serverInfo": {}})));
        assert_eq!(
            up[0],
            Effect::Server(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        );
        assert_eq!(up[1], Effect::Server(read(2)));
        assert_eq!(
            shim.from_agent(read(3)),
            vec![Effect::Server(read(3))],
            "then calls go straight through"
        );
    }

    #[test]
    fn a_refused_call_is_an_error_and_an_unreachable_route_runs_the_tool_unrecorded() {
        let route = Script::new(json!({"action": "refuse", "why": "strict"}), Value::Null);
        let mut shim = Shim::new(&route, true);
        let out = shim.from_agent(read(1));
        assert_eq!(
            out,
            vec![Effect::Agent(
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": REFUSED, "message": "strict"}})
            )]
        );
        let down = Script::new(Value::Null, Value::Null);
        let mut shim = Shim::new(&down, true);
        let up = shim.from_agent(rpc(1, "initialize", json!({})));
        assert_eq!(
            up[0],
            Effect::Start,
            "no handshake kept, so the server starts"
        );
        let out = shim.from_agent(read(2));
        assert!(
            matches!(&out[0], Effect::Note(n) if n.contains("unrecorded")),
            "{out:?}"
        );
        assert_eq!(out[1], Effect::Server(read(2)));
        shim.from_server(answered(json!(2), json!({})));
        assert!(down.ops("result").is_empty(), "no ticket, nothing recorded");
    }

    #[test]
    fn every_call_names_its_session_and_no_two_shims_share_one() {
        let route = Script::new(json!({"action": "forward"}), Value::Null);
        let mut one = Shim::new(&route, false);
        let mut two = Shim::new(&route, false);
        one.from_agent(read(1));
        one.from_agent(read(2));
        two.from_agent(read(3));
        let sessions: Vec<String> = route
            .ops("call")
            .iter()
            .map(|op| op["session"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(sessions[0], sessions[1]);
        assert_ne!(sessions[0], sessions[2]);
    }
}
