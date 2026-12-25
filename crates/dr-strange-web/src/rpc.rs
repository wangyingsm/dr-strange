//! JSON-RPC 2.0 framing and dispatch (arch/08 §1, 00-overview §2). This is the
//! project-wide wire protocol — MCP is itself JSON-RPC 2.0, so this backend is
//! the first draft of the eventual network server, not a bespoke one-off.
//!
//! [`handle`] is pure and synchronous: bytes in, an optional response `Value`
//! out. The HTTP/WebSocket layers ([`crate::server`]) run it on a blocking
//! task (the core is sync) and never touch the protocol rules themselves,
//! which keeps this fully unit-testable without a running server.

use serde_json::{Value, json};

use crate::auth::{Access, Auth};
use crate::methods::{self, Ctx};

// ---- error model ----------------------------------------------------------

/// A JSON-RPC 2.0 error object. Reserved codes are from the spec; application
/// errors (a bad plane name, a malformed plan) use the server-error code
/// `-32000` so clients can tell "you asked wrong" from "the protocol broke".
#[derive(Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self::new(-32600, msg)
    }
    pub fn method_not_found(method: &str) -> Self {
        Self::new(-32601, format!("method not found: {method}"))
    }
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self::new(-32602, msg)
    }
    /// Application-level failure surfaced by the core (server-error range).
    pub fn server(msg: impl Into<String>) -> Self {
        Self::new(-32000, msg)
    }
    /// A method was called without a valid credential. The whole surface is
    /// authenticated, so this covers reads too. JSON-RPC has no standard auth
    /// code; `-32001` sits in the app server-error band and is distinct from
    /// `-32000` so clients (and the SDKs) can detect an auth failure — the wire
    /// analogue of HTTP 401.
    pub fn unauthorized() -> Self {
        Self::new(
            -32001,
            "unauthorized: set DRSG_TOKEN and send it as `Authorization: Bearer <token>` (WebSocket: `?token=<token>`)",
        )
    }
    /// A bounded wait expired — currently only the write-transaction slot, held
    /// by another client's long write. Distinct from `-32000` because it is the
    /// one server error that is *worth retrying unchanged*: nothing was
    /// attempted and the request was not wrong. An agent that cannot tell the
    /// two apart either retries what will never succeed or gives up on what
    /// would have.
    pub fn timeout(msg: impl Into<String>) -> Self {
        Self::new(-32002, msg)
    }

    fn to_value(&self) -> Value {
        let mut obj = json!({ "code": self.code, "message": self.message });
        if let Some(data) = &self.data {
            obj["data"] = data.clone();
        }
        obj
    }
}

fn error_response(id: Value, err: &RpcError) -> Value {
    json!({ "jsonrpc": "2.0", "error": err.to_value(), "id": id })
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "result": result, "id": id })
}

// ---- entry point ----------------------------------------------------------

/// The most requests one JSON-RPC batch may carry. A batch runs its items
/// in sequence on one blocking task and answers as one body, so it was a
/// way to multiply one request's cost by the body limit — 64 MiB of
/// `plane.find` in one call — and to make an unauthorized batch a
/// brute-force loop with no round trips. A larger batch is refused whole
/// (-32600), before any item runs. Clients that need more send more bodies.
pub const MAX_BATCH: usize = 64;

/// Parses and dispatches one JSON-RPC message (single or batch). Returns the
/// response `Value`, or `None` when nothing is owed to the caller — a batch of
/// only notifications, or a single notification (a request with no `id`).
pub fn handle(ctx: &Ctx<'_>, auth: &Auth<'_>, body: &[u8]) -> Option<Value> {
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        // Parse errors carry a null id per spec §5.1.
        Err(e) => {
            return Some(error_response(
                Value::Null,
                &RpcError::new(-32700, format!("parse error: {e}")),
            ));
        }
    };

    match parsed {
        Value::Array(items) => {
            if items.is_empty() {
                return Some(error_response(
                    Value::Null,
                    &RpcError::invalid_request("empty batch"),
                ));
            }
            if items.len() > MAX_BATCH {
                return Some(error_response(
                    Value::Null,
                    &RpcError::invalid_request(format!(
                        "batch of {} exceeds the limit of {MAX_BATCH} requests",
                        items.len()
                    )),
                ));
            }
            let responses: Vec<Value> = items
                .into_iter()
                .filter_map(|item| handle_single(ctx, auth, item))
                .collect();
            // An all-notification batch produces no response at all.
            if responses.is_empty() {
                None
            } else {
                Some(Value::Array(responses))
            }
        }
        obj @ Value::Object(_) => handle_single(ctx, auth, obj),
        _ => Some(error_response(
            Value::Null,
            &RpcError::invalid_request("request must be an object or array"),
        )),
    }
}

/// One request object → its response, or `None` for a notification (no `id`).
/// A notification never yields a response even when it errors (spec §4.1).
fn handle_single(ctx: &Ctx<'_>, auth: &Auth<'_>, msg: Value) -> Option<Value> {
    let Value::Object(map) = msg else {
        return Some(error_response(
            Value::Null,
            &RpcError::invalid_request("request must be an object"),
        ));
    };

    // Presence of `id`, not its value, distinguishes a call from a
    // notification — `"id": null` is still a call (answered with a null id).
    let is_notification = !map.contains_key("id");
    let id = map.get("id").cloned().unwrap_or(Value::Null);

    let dispatch = || -> Result<Value, RpcError> {
        if map.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(RpcError::invalid_request(
                "missing or bad `jsonrpc` version",
            ));
        }
        let method = map
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_request("missing `method`"))?;
        let params = map.get("params").cloned().unwrap_or(Value::Null);
        dispatch_method(ctx, auth, method, params)
    };

    // Name for the log line (before dispatch consumes `map` borrows).
    let method_name = map
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    let started = std::time::Instant::now();
    let result = dispatch();
    let elapsed_ms = started.elapsed().as_millis();
    match &result {
        Ok(_) => tracing::debug!(method = method_name, elapsed_ms, "rpc ok"),
        Err(e) => tracing::warn!(
            method = method_name,
            elapsed_ms,
            code = e.code,
            error = %e.message,
            "rpc error",
        ),
    }
    if is_notification {
        return None;
    }
    Some(match result {
        Ok(value) => ok_response(id, value),
        Err(err) => error_response(id, &err),
    })
}

/// Every dispatched method name — the server's declared RPC surface. Kept in
/// lockstep with [`dispatch_method`] (right below) and cross-checked against the
/// OpenRPC schema by the drift test, so the schema, this list, and dispatch can
/// never silently disagree. Test-only: its sole purpose is that cross-check.
#[cfg(test)]
const METHODS: &[&str] = &[
    "rpc.discover",
    "db.stats",
    "db.catalog",
    "db.mount",
    "db.unmount",
    "db.mounts",
    "plugin.list",
    "plugin.catalog",
    "plugin.install",
    "plugin.remove",
    "plane.list",
    "plane.vectorize",
    "plane.catalog",
    "node.get",
    "plane.history",
    "plane.neighbors",
    "plane.search",
    "plane.query",
    "plane.cypher",
    "plane.find",
    "plane.algo",
    "plane.hybrid",
    "plane.ask",
    "plane.indexes",
    "index.ensure",
    "graph.seed",
    "graph.expand",
    "digest.run",
    "digest.write",
    "ops.deploys",
    "node.create",
    "node.update",
    "node.delete",
    "edge.create",
    "edge.update",
    "edge.delete",
    "plane.create",
    "plane.rename",
    "plane.set_props",
    "plane.delete",
    "plane.attach",
    "plane.detach",
    "plane.attachments",
];

/// Dispatch one method. Every arm declares the [`Access`] it requires via the
/// `guarded!` macro, so a method cannot be added without classifying it — an
/// ungated write can't ship by omission. The gate runs before the handler, so
/// an unauthorized caller never reaches the core.
fn dispatch_method(
    ctx: &Ctx<'_>,
    auth: &Auth<'_>,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    /// `guarded!(<access>, <handler-call>)` — enforce the access level, then run.
    macro_rules! guarded {
        ($access:expr, $call:expr) => {{
            if !auth.allows($access) {
                return Err(RpcError::unauthorized());
            }
            $call
        }};
    }

    // A mounted plane lives in another database (issue #44), so the plane
    // these params name decides which one the handlers read. Resolved here,
    // once, rather than in each method: `plane` is the one key that means
    // "the plane to act on", and a method that resolved for itself could
    // read one database and write another.
    //
    // The `Arc` is bound before the context that borrows it, so the mounted
    // database outlives every handle taken from it during this call.
    let mut params = params;
    let mounted = ctx.mounted(&mut params);
    let on_mount = mounted.as_deref().map(|db| ctx.on(db));
    let ctx = on_mount.as_ref().unwrap_or(ctx);

    match method {
        "rpc.discover" => guarded!(Access::Read, methods::rpc_discover(ctx)),
        "db.stats" => guarded!(Access::Read, methods::db_stats(ctx)),
        "db.catalog" => guarded!(Access::Read, methods::db_catalog(ctx)),
        // Opening a database the caller names, and serving what is in it:
        // the admin tier, and confined to `[server] mount_root` besides.
        "db.mount" => guarded!(Access::Admin, methods::db_mount(ctx, params)),
        "db.unmount" => guarded!(Access::Admin, methods::db_unmount(ctx, params)),
        "db.mounts" => guarded!(Access::Read, methods::db_mounts(ctx)),
        "plugin.list" => guarded!(Access::Read, methods::plugin_list(ctx)),
        "plugin.catalog" => guarded!(Access::Read, methods::plugin_catalog(ctx)),
        "plugin.install" => guarded!(Access::Write, methods::plugin_install(ctx, params)),
        "plugin.remove" => guarded!(Access::Write, methods::plugin_remove(ctx, params)),
        // Writes vectors and spends the server's provider budget.
        "plane.vectorize" => guarded!(Access::Write, methods::plane_vectorize(ctx, params)),
        "plane.list" => guarded!(Access::Read, methods::plane_list(ctx)),
        "plane.catalog" => guarded!(Access::Read, methods::plane_catalog(ctx, params)),
        "node.get" => guarded!(Access::Read, methods::node_get(ctx, params)),
        "plane.history" => guarded!(Access::Read, methods::plane_history(ctx, params)),
        "plane.neighbors" => guarded!(Access::Read, methods::plane_neighbors(ctx, params)),
        "plane.search" => guarded!(Access::Read, methods::plane_search(ctx, params)),
        "plane.query" => guarded!(Access::Read, methods::plane_query(ctx, params)),
        // The language can mutate (CREATE/SET/DELETE/MERGE), so it's write-gated
        // even for a read query (the single-token model collapses the levels).
        "plane.cypher" => guarded!(Access::Write, methods::plane_cypher(ctx, params)),
        "plane.find" => guarded!(Access::Read, methods::plane_find(ctx, params)),
        "plane.algo" => guarded!(Access::Read, methods::plane_algo(ctx, params)),
        // Reads only, but it spends the server's embedding credentials for the
        // vector channel — the same privileged tier as `plane.find` semantic.
        "plane.hybrid" => guarded!(Access::Read, methods::plane_hybrid(ctx, params)),
        // Read-only (the generated plan can't write), but spends the server's
        // chat credentials — same privileged-read tier as hybrid/semantic.
        "plane.ask" => guarded!(Access::Read, methods::plane_ask(ctx, params)),
        "plane.indexes" => guarded!(Access::Read, methods::plane_indexes(ctx, params)),
        // Declaring an index is a schema-level change (and can build over all
        // matching nodes), so it sits at the admin tier like plane management.
        "index.ensure" => guarded!(Access::Admin, methods::index_ensure(ctx, params)),
        "graph.seed" => guarded!(Access::Read, methods::graph_seed(ctx, params)),
        "graph.expand" => guarded!(Access::Read, methods::graph_expand(ctx, params)),
        // `digest.run` writes nothing, but it spends the server's provider
        // credentials (the LLM + embedding calls), so it's a privileged op.
        "digest.run" => guarded!(Access::Write, methods::digest_run(ctx, params)),
        "digest.write" => guarded!(Access::Write, methods::digest_write(ctx, params)),
        // A rollout import writes the ops plane, and creates it when the tree
        // declared nothing yet — the same tier `ops deploys --apply` needs.
        "ops.deploys" => guarded!(Access::Write, methods::ops_deploys(ctx, params)),
        // Granular mutations (arch/09 §3).
        "node.create" => guarded!(Access::Write, methods::node_create(ctx, params)),
        "node.update" => guarded!(Access::Write, methods::node_update(ctx, params)),
        "node.delete" => guarded!(Access::Write, methods::node_delete(ctx, params)),
        "edge.create" => guarded!(Access::Write, methods::edge_create(ctx, params)),
        "edge.update" => guarded!(Access::Write, methods::edge_update(ctx, params)),
        "edge.delete" => guarded!(Access::Write, methods::edge_delete(ctx, params)),
        // Plane administration (arch/09 §3) — the strictest tier.
        "plane.create" => guarded!(Access::Admin, methods::plane_create(ctx, params)),
        "plane.rename" => guarded!(Access::Admin, methods::plane_rename(ctx, params)),
        "plane.set_props" => guarded!(Access::Admin, methods::plane_set_props(ctx, params)),
        "plane.delete" => guarded!(Access::Admin, methods::plane_delete(ctx, params)),
        // Plane lifecycle, like the four above: an attachment is the plane's
        // own property, and this is the gate that validates what goes in it.
        "plane.attach" => guarded!(Access::Admin, methods::plane_attach(ctx, params)),
        "plane.detach" => guarded!(Access::Admin, methods::plane_detach(ctx, params)),
        "plane.attachments" => guarded!(Access::Read, methods::plane_attachments(ctx, params)),
        other => Err(RpcError::method_not_found(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dr_strange_core::{Database, Properties};

    /// An in-memory DB with one node ("alice") on the startup plane.
    fn seeded() -> Database {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let mut txn = plane.write().unwrap();
        txn.create_node_with_key("alice", &["Person"], Properties::new())
            .unwrap();
        txn.commit().unwrap();
        db
    }

    /// An in-memory DB with alice —KNOWS→ bob on the startup plane; returns
    /// the two node ids so tests need not assume the id base.
    fn seeded_graph() -> (Database, u64, u64) {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let mut txn = plane.write().unwrap();
        let alice = txn
            .create_node_with_key("alice", &["Person"], Properties::new())
            .unwrap();
        let bob = txn
            .create_node_with_key("bob", &["Person"], Properties::new())
            .unwrap();
        txn.create_edge(alice, bob, "KNOWS", Properties::new())
            .unwrap();
        txn.commit().unwrap();
        (db, alice.0, bob.0)
    }

    fn ctx_for(db: &Database) -> Ctx<'_> {
        Ctx {
            db,
            db_path: None,
            instance: None,
            mount_root: None,
            digest: crate::DigestDefaults::default(),
            deadline: None,
            history_limit: Database::DEFAULT_HISTORY,
            configured_provider: None,
            retain_commits: Some(crate::DEFAULT_RETAIN_COMMITS),
        }
    }

    fn call(db: &Database, body: &str) -> Option<Value> {
        handle(&ctx_for(db), &Auth::allow_all(), body.as_bytes())
    }

    /// Dispatch `body` under an explicit authorizer + credentials (for the auth
    /// gate tests).
    fn call_as(db: &Database, auth: &Auth<'_>, body: &str) -> Option<Value> {
        let ctx = Ctx {
            db,
            db_path: None,
            instance: None,
            mount_root: None,
            digest: crate::DigestDefaults::default(),
            deadline: None,
            history_limit: Database::DEFAULT_HISTORY,
            configured_provider: None,
            retain_commits: Some(crate::DEFAULT_RETAIN_COMMITS),
        };
        handle(&ctx, auth, body.as_bytes())
    }

    /// Extract the error code from a (single) response.
    fn err_code(resp: &Value) -> i64 {
        resp["error"]["code"].as_i64().unwrap()
    }

    /// The error code if the response is an error, else `None` (a success).
    fn err_code_opt(resp: &Value) -> Option<i64> {
        resp.get("error").and_then(|e| e["code"].as_i64())
    }

    #[test]
    fn parse_error_has_null_id() {
        let db = seeded();
        let resp = call(&db, "{ not json").unwrap();
        assert_eq!(err_code(&resp), -32700);
        assert!(resp["id"].is_null());
    }

    #[test]
    fn non_object_request_is_invalid() {
        let db = seeded();
        let resp = call(&db, "123").unwrap();
        assert_eq!(err_code(&resp), -32600);
    }

    #[test]
    fn empty_batch_is_invalid() {
        let db = seeded();
        let resp = call(&db, "[]").unwrap();
        assert_eq!(err_code(&resp), -32600);
    }

    #[test]
    fn missing_jsonrpc_version_is_invalid() {
        let db = seeded();
        let resp = call(&db, r#"{"method":"db.stats","id":1}"#).unwrap();
        assert_eq!(err_code(&resp), -32600);
    }

    #[test]
    fn unknown_method_is_not_found() {
        let db = seeded();
        let resp = call(&db, r#"{"jsonrpc":"2.0","method":"nope","id":1}"#).unwrap();
        assert_eq!(err_code(&resp), -32601);
    }

    #[test]
    fn notification_yields_no_response() {
        let db = seeded();
        // No `id` field ⇒ notification ⇒ nothing owed, even for a real method.
        assert!(call(&db, r#"{"jsonrpc":"2.0","method":"db.stats"}"#).is_none());
    }

    #[test]
    fn notification_errors_are_still_silent() {
        let db = seeded();
        assert!(call(&db, r#"{"jsonrpc":"2.0","method":"nope"}"#).is_none());
    }

    #[test]
    fn db_stats_counts() {
        let db = seeded();
        let resp = call(&db, r#"{"jsonrpc":"2.0","method":"db.stats","id":7}"#).unwrap();
        assert_eq!(resp["id"], 7);
        assert_eq!(resp["result"]["nodes"], 1);
        assert!(resp["result"]["planes"].as_u64().unwrap() >= 1);
        assert_eq!(resp["result"]["persistent"], false);
        // Memory: the plugin gauge is always a number (zero with nothing
        // loaded); the resident set is null where the platform has no
        // `/proc`, so only its shape is asserted.
        assert!(resp["result"]["plugin_bytes"].as_u64().is_some());
        assert!(resp["result"]["rss_bytes"].is_null() || resp["result"]["rss_bytes"].is_u64());
    }

    #[test]
    fn plane_list_includes_startup() {
        let db = seeded();
        let resp = call(&db, r#"{"jsonrpc":"2.0","method":"plane.list","id":1}"#).unwrap();
        let arr = resp["result"].as_array().unwrap();
        assert!(arr.iter().any(|p| p["name"] == "startup"));
    }

    #[test]
    fn node_get_by_key() {
        let db = seeded();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.get","params":{"plane":"startup","key":"alice"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(resp["result"]["external_key"], "alice");
        assert_eq!(resp["result"]["labels"][0], "Person");
    }

    /// `plane.query` runs the plan it is given, projection and all: one that
    /// projects answers with columns and rows rather than nodes.
    #[test]
    fn plane_query_returns_a_table_when_the_plan_projects() {
        let db = seeded();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.query","params":{"plane":"startup","plan":{
                 "source":{"ScanLabel":"Person"},
                 "steps":[],
                 "project":{"items":[
                     {"name":"who","expr":{"Value":"ExternalKey"}},
                     {"name":"n","expr":{"Agg":{"func":"Count","arg":null,"distinct":false}}}
                 ],"distinct":false,"order_by":[],"skip":null,"limit":null}
               }},"id":1}"#,
        )
        .unwrap();
        assert_eq!(resp["result"]["columns"], serde_json::json!(["who", "n"]));
        assert_eq!(resp["result"]["rows"], serde_json::json!([["alice", 1]]));
    }

    /// Without a projection the same method answers as before: the branch is
    /// a fork in the reply, not a change of contract.
    #[test]
    fn plane_query_without_a_projection_still_returns_nodes() {
        let db = seeded();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.query","params":{"plane":"startup",
                 "plan":{"source":{"ScanLabel":"Person"},"steps":[]}},"id":1}"#,
        )
        .unwrap();
        assert_eq!(resp["result"][0]["external_key"], "alice");
    }

    #[test]
    fn node_get_without_selector_is_invalid_params() {
        let db = seeded();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.get","params":{"plane":"startup"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32602);
    }

    #[test]
    fn unknown_plane_is_server_error() {
        let db = seeded();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.catalog","params":{"plane":"ghost"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32000);
    }

    #[test]
    fn batch_returns_one_response_per_call() {
        let db = seeded();
        let resp = call(
            &db,
            r#"[{"jsonrpc":"2.0","method":"db.stats","id":1},
                {"jsonrpc":"2.0","method":"plane.list","id":2}]"#,
        )
        .unwrap();
        assert_eq!(resp.as_array().unwrap().len(), 2);
    }

    #[test]
    fn plane_find_matches_key_and_label_case_insensitively() {
        let db = seeded(); // one node: key "alice", label "Person"

        // Substring of the key, wrong case — still a hit, flagged as a key match.
        let hit = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"ALI"},"id":1}"#,
        )
        .unwrap();
        let nodes = hit["result"]["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["external_key"], "alice");
        assert_eq!(nodes[0]["match"], "key");
        assert_eq!(hit["result"]["truncated"], false);

        // Label substring, different case.
        let by_label = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"pers"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(by_label["result"]["nodes"][0]["match"], "label: Person");

        // No match.
        let miss = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"zzz"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(miss["result"]["nodes"].as_array().unwrap().len(), 0);
        assert_eq!(miss["result"]["edges"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn semantic_find_falls_back_to_text_when_unavailable() {
        let db = seeded(); // "alice", no embeddings
        // deepseek has no embedding model, so semantic can't run (no network
        // hit) — the request must fall back to the text scan with a note.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"ali","semantic":true,"provider":"deepseek"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(resp["result"]["mode"], "text");
        assert!(
            resp["result"]["note"]
                .as_str()
                .unwrap()
                .contains("semantic search unavailable")
        );
        assert_eq!(resp["result"]["nodes"][0]["external_key"], "alice");
    }

    /// The SSRF guard at the wire: a provider that is a URL is refused as
    /// the client's error before any provider is built, on every method
    /// that takes one.
    #[test]
    fn a_raw_url_provider_is_invalid_params_on_every_method() {
        let db = seeded();
        let url = "http://169.254.169.254/latest";
        let cases = [
            format!(
                r#"{{"jsonrpc":"2.0","method":"plane.find","params":{{"plane":"startup","q":"ali","semantic":true,"provider":"{url}"}},"id":1}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","method":"plane.hybrid","params":{{"plane":"startup","q":"ali","vector_prop":"embedding","provider":"{url}"}},"id":1}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","method":"plane.ask","params":{{"plane":"startup","question":"who?","provider":"{url}"}},"id":1}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","method":"plane.ask","params":{{"plane":"startup","question":"who?","provider":"deepseek","embed_provider":"{url}"}},"id":1}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","method":"plane.cypher","params":{{"plane":"startup","query":"MATCH (n) RETURN n","embed":"{url}"}},"id":1}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","method":"plane.vectorize","params":{{"plane":"startup","embed":"{url}"}},"id":1}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","method":"digest.run","params":{{"plane":"startup","text":"x","chat":"{url}"}},"id":1}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","method":"digest.run","params":{{"plane":"startup","text":"x","chat":"deepseek","embed":"{url}"}},"id":1}}"#
            ),
        ];
        for body in &cases {
            let resp = call(&db, body).unwrap();
            assert_eq!(err_code(&resp), -32602, "{body}\n{resp}");
            assert!(!resp["error"]["message"].as_str().unwrap().contains(url));
        }
    }

    /// A database on disk holding one named plane with one keyed node.
    fn store(dir: &std::path::Path, plane: &str) -> std::path::PathBuf {
        let path = dir.join(plane);
        let db = Database::open(&path).unwrap();
        let p = db.create_plane(plane, Properties::new()).unwrap();
        let mut txn = p.write().unwrap();
        txn.create_node_with_key(&format!("{plane}::thing"), &["Thing"], Properties::new())
            .unwrap();
        txn.commit().unwrap();
        db.save_sidecars();
        drop(db);
        path
    }

    /// Dispatch against an instance rather than a bare database — what a
    /// server does, and the only way a mounted plane is reachable.
    fn call_on(instance: &dr_strange_core::Instance, body: &str) -> Option<Value> {
        call_granted(instance, None, &Auth::allow_all(), body)
    }

    /// The same, with the directory a `db.mount` may open from and the
    /// credentials to attempt it under.
    fn call_granted(
        instance: &dr_strange_core::Instance,
        grant: Option<&std::path::Path>,
        auth: &Auth<'_>,
        body: &str,
    ) -> Option<Value> {
        let ctx = Ctx {
            db: instance.host(),
            db_path: None,
            instance: Some(instance),
            mount_root: grant,
            digest: crate::DigestDefaults::default(),
            deadline: None,
            history_limit: Database::DEFAULT_HISTORY,
            configured_provider: None,
            retain_commits: Some(crate::DEFAULT_RETAIN_COMMITS),
        };
        handle(&ctx, auth, body.as_bytes())
    }

    fn empty_instance() -> dr_strange_core::Instance {
        dr_strange_core::Instance::new(std::sync::Arc::new(Database::in_memory().unwrap()))
    }

    /// Every method takes the plane it acts on under one key, so routing a
    /// request to the database holding that plane is resolved once, at
    /// dispatch — and a method that never heard of mounts answers across
    /// them (issue #44).
    #[test]
    fn a_method_answers_on_a_mounted_planes_own_database() {
        let tmp = tempfile::tempdir().unwrap();
        let orders = store(tmp.path(), "svc-orders");
        let instance =
            dr_strange_core::Instance::new(std::sync::Arc::new(Database::in_memory().unwrap()));
        instance
            .mount(dr_strange_core::Mounting {
                path: &orders,
                as_prefix: None,
                grant: None,
                remember: false,
            })
            .unwrap();

        // `node.get` is an ordinary read method: it was not touched, and it
        // reaches a database this process did not open as its own.
        let got = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"node.get",
                "params":{"plane":"svc-orders","key":"svc-orders::thing"}}"#,
        )
        .unwrap();
        assert_eq!(got["result"]["labels"][0], "Thing", "{got}");

        // A plane nothing serves is still the handler's own miss, not a
        // second error invented at dispatch.
        let miss = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"node.get",
                "params":{"plane":"nope","key":"x"}}"#,
        )
        .unwrap();
        assert!(
            miss["error"]["message"].as_str().unwrap().contains("nope"),
            "{miss}"
        );

        // `plane.list` is the instance's whole set, each naming its mount.
        let listed = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"plane.list"}"#,
        )
        .unwrap();
        let rows = listed["result"].as_array().unwrap();
        let orders_row = rows
            .iter()
            .find(|r| r["name"] == "svc-orders")
            .unwrap_or_else(|| panic!("{listed}"));
        assert_eq!(orders_row["mount"], "svc-orders", "{listed}");
        assert_eq!(orders_row["nodes"], 1, "{listed}");
        let host_row = rows.iter().find(|r| r["name"] == "startup").unwrap();
        assert!(host_row["mount"].is_null(), "the host's own: {listed}");
    }

    /// Under a prefix the plane is `far/svc-orders` here and `svc-orders`
    /// there, so dispatch rewrites the name before the handler reads it.
    #[test]
    fn a_prefixed_mounts_plane_is_asked_for_by_its_own_name_there() {
        let tmp = tempfile::tempdir().unwrap();
        let orders = store(tmp.path(), "svc-orders");
        let instance =
            dr_strange_core::Instance::new(std::sync::Arc::new(Database::in_memory().unwrap()));
        instance
            .mount(dr_strange_core::Mounting {
                path: &orders,
                as_prefix: Some("far"),
                grant: None,
                remember: false,
            })
            .unwrap();

        let got = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"node.get",
                "params":{"plane":"far/svc-orders","key":"svc-orders::thing"}}"#,
        )
        .unwrap();
        assert_eq!(got["result"]["labels"][0], "Thing", "{got}");

        // The unprefixed name reaches nothing: that is what the prefix is for.
        let bare = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"node.get",
                "params":{"plane":"svc-orders","key":"svc-orders::thing"}}"#,
        )
        .unwrap();
        assert!(bare.get("error").is_some(), "{bare}");
    }

    /// Mounting over the wire: the grant is the operator's, the mount is the
    /// caller's, and the planes answer at once on a running server.
    #[test]
    fn a_database_is_mounted_and_unmounted_on_a_running_server() {
        let tmp = tempfile::tempdir().unwrap();
        let granted = tmp.path().join("repos");
        std::fs::create_dir_all(&granted).unwrap();
        let orders = store(&granted, "svc-orders");
        let instance = empty_instance();
        let auth = Auth::allow_all();
        let mount = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"db.mount","params":{{"path":"{}"}}}}"#,
            orders.display()
        );

        let out = call_granted(&instance, Some(&granted), &auth, &mount).unwrap();
        assert_eq!(out["result"]["name"], "svc-orders", "{out}");
        assert_eq!(out["result"]["planes"][0], "svc-orders", "{out}");
        // Every database carries `startup`; it is held and not served.
        assert_eq!(out["result"]["skipped"][0], "startup", "{out}");

        // The plane answers immediately, through a method that never heard
        // of mounts.
        let got = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"node.get",
                "params":{"plane":"svc-orders","key":"svc-orders::thing"}}"#,
        )
        .unwrap();
        assert_eq!(got["result"]["labels"][0], "Thing", "{got}");

        // `db.mounts` says what is served and where each part came from.
        let listed = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"db.mounts"}"#,
        )
        .unwrap();
        assert_eq!(
            listed["result"]["mounts"][0]["name"], "svc-orders",
            "{listed}"
        );
        assert_eq!(
            listed["result"]["mounts"][0]["path"],
            orders.display().to_string(),
            "{listed}"
        );
        let planes = listed["result"]["planes"].as_array().unwrap();
        assert!(
            planes
                .iter()
                .any(|p| p["plane"] == "svc-orders" && p["mount"] == "svc-orders"),
            "{listed}"
        );

        // Unmounting is said, and so is unmounting what is not there.
        let gone = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"db.unmount","params":{"name":"svc-orders"}}"#,
        )
        .unwrap();
        assert_eq!(gone["result"]["unmounted"], true, "{gone}");
        let again = call_on(
            &instance,
            r#"{"jsonrpc":"2.0","id":1,"method":"db.unmount","params":{"name":"svc-orders"}}"#,
        )
        .unwrap();
        assert_eq!(again["result"]["unmounted"], false, "{again}");
        assert!(again.get("error").is_none(), "absent is a no-op: {again}");
    }

    /// The path is the operator's grant to make, so a caller naming one
    /// outside it is refused — and a server granted nothing mounts nothing,
    /// which is the default rather than a wide one.
    #[test]
    fn mounting_is_confined_to_the_directory_the_operator_granted() {
        let tmp = tempfile::tempdir().unwrap();
        let granted = tmp.path().join("repos");
        std::fs::create_dir_all(&granted).unwrap();
        let outside = store(tmp.path(), "elsewhere");
        let instance = empty_instance();
        let auth = Auth::allow_all();
        let mount = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"db.mount","params":{{"path":"{}"}}}}"#,
            outside.display()
        );

        let refused = call_granted(&instance, Some(&granted), &auth, &mount).unwrap();
        let said = refused["error"]["message"].as_str().unwrap();
        assert!(said.contains("elsewhere"), "{said}");
        assert!(said.contains("mount_root"), "it names the widening: {said}");

        // No grant at all: nothing is mounted, and the answer says why.
        let ungranted = call_granted(&instance, None, &auth, &mount).unwrap();
        let said = ungranted["error"]["message"].as_str().unwrap();
        assert!(said.contains("mount_root"), "{said}");
        assert!(instance.mounts().is_empty());
    }

    /// Opening a database the caller names is the admin tier, like the plane
    /// writes — a read token cannot widen what this process serves.
    #[test]
    fn mounting_is_gated_like_the_other_instance_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let orders = store(tmp.path(), "svc-orders");
        let instance = empty_instance();
        let token = SharedToken::new(Some("s3cret".into()));
        let mount = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"db.mount","params":{{"path":"{}"}}}}"#,
            orders.display()
        );

        let denied = call_granted(
            &instance,
            Some(tmp.path()),
            &Auth::new(&token, native(None)),
            &mount,
        )
        .unwrap();
        assert_eq!(err_code(&denied), -32001);
        assert!(instance.mounts().is_empty());

        let ok = call_granted(
            &instance,
            Some(tmp.path()),
            &Auth::new(&token, native(Some("s3cret"))),
            &mount,
        )
        .unwrap();
        assert!(ok.get("error").is_none(), "{ok}");
    }

    /// The configured provider is the one non-preset name a request may use.
    #[test]
    fn the_configured_provider_passes_the_guard() {
        let db = seeded();
        let ctx = Ctx {
            db: &db,
            db_path: None,
            instance: None,
            mount_root: None,
            digest: crate::DigestDefaults::default(),
            deadline: None,
            history_limit: Database::DEFAULT_HISTORY,
            configured_provider: Some("http://embed.internal/v1"),
            retain_commits: None,
        };
        // A configured URL has no default embedding model, so the build fails
        // *after* the guard — a -32000 with the model complaint, not -32602.
        let resp = handle(
            &ctx,
            &Auth::allow_all(),
            br#"{"jsonrpc":"2.0","method":"plane.vectorize","params":{"plane":"startup","embed":"http://embed.internal/v1"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32000, "{resp}");
        assert!(
            resp["error"]["message"]
                .as_str()
                .unwrap()
                .contains("embedding model")
        );
    }

    #[test]
    fn plane_find_matches_edges_by_type() {
        let (db, alice, bob) = seeded_graph(); // alice -KNOWS-> bob

        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"know"},"id":1}"#,
        )
        .unwrap();
        // No node has "know" in it; the KNOWS edge does.
        assert_eq!(resp["result"]["nodes"].as_array().unwrap().len(), 0);
        let edges = resp["result"]["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0]["type"], "KNOWS");
        assert_eq!(edges[0]["match"], "type");
        assert_eq!(edges[0]["src"], alice);
        assert_eq!(edges[0]["dst"], bob);
    }

    /// `db.stats` says how deep the history the server keeps goes — the
    /// slider's depth, in one number a dashboard can show.
    #[test]
    fn db_stats_reports_the_retention() {
        let db = seeded();
        let resp = call(&db, r#"{"jsonrpc":"2.0","method":"db.stats","id":1}"#).unwrap();
        assert_eq!(
            resp["result"]["retain_commits"],
            crate::DEFAULT_RETAIN_COMMITS
        );
        let mut ctx = ctx_for(&db);
        ctx.retain_commits = None;
        let resp = handle(
            &ctx,
            &Auth::allow_all(),
            br#"{"jsonrpc":"2.0","method":"db.stats","id":1}"#,
        )
        .unwrap();
        assert!(resp["result"]["retain_commits"].is_null());
    }

    /// On the native backend the window `plane.history` reports starts at
    /// the retained floor: with `retain_commits` = 3 and more commits than
    /// that, `oldest` is three back from `latest`, never the first commit.
    /// This is what keeps the slider from advertising depth retention has
    /// reclaimed.
    #[cfg(feature = "native-backend")]
    #[test]
    fn plane_history_spans_only_the_retained_commits() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("t.drsg")).unwrap();
        let plane = db.plane("startup").unwrap();
        for i in 0..6 {
            let mut txn = plane.write().unwrap();
            txn.create_node_with_key(&format!("n{i}"), &["N"], Properties::new())
                .unwrap();
            txn.commit().unwrap();
        }
        let unbounded = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.history","params":{},"id":1}"#,
        )
        .unwrap();
        let latest = unbounded["result"]["latest"].as_u64().unwrap();
        assert!(latest - unbounded["result"]["oldest"].as_u64().unwrap() >= 5);
        db.set_retention(Some(3));
        let bounded = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.history","params":{},"id":1}"#,
        )
        .unwrap();
        assert_eq!(bounded["result"]["latest"], latest);
        assert_eq!(bounded["result"]["oldest"], latest - 3, "{bounded}");
    }

    #[test]
    fn graph_seed_returns_induced_subgraph() {
        let (db, _, _) = seeded_graph();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"graph.seed","params":{"plane":"startup"},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["nodes"].as_array().unwrap().len(), 2);
        // The alice→bob edge is induced (both endpoints in the set).
        assert_eq!(r["edges"].as_array().unwrap().len(), 1);
        assert_eq!(r["edges"][0]["type"], "KNOWS");
        assert_eq!(r["total"], 2);
        assert_eq!(r["truncated"], false);
    }

    #[test]
    fn graph_seed_respects_limit_and_reports_total() {
        let (db, _, _) = seeded_graph();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"graph.seed","params":{"plane":"startup","limit":1},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(r["total"], 2);
        assert_eq!(r["truncated"], true);
    }

    /// A plane wider than one scan page: a hub wired to a leaf on every
    /// page, plus a rival hub of equal degree created later. Returns the db
    /// and the ids of (hub, rival) — the two the ranking must place first,
    /// hub before rival because ties break on id.
    fn paged_graph() -> (Database, u64, u64) {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let mut txn = plane.write().unwrap();
        let hub = txn
            .create_node_with_key("hub", &["Hub"], Properties::new())
            .unwrap();
        let mut leaves = Vec::new();
        for i in 0..(crate::methods::SCAN_PAGE as usize + 50) {
            let leaf = txn
                .create_node_with_key(&format!("leaf-{i}"), &["Leaf"], Properties::new())
                .unwrap();
            leaves.push(leaf);
            if i % 500 == 0 {
                txn.create_edge(hub, leaf, "SPOKE", Properties::new())
                    .unwrap();
            }
        }
        let rival = txn
            .create_node_with_key("rival", &["Hub"], Properties::new())
            .unwrap();
        for leaf in leaves.iter().rev().take(5) {
            txn.create_edge(rival, *leaf, "SPOKE", Properties::new())
                .unwrap();
        }
        txn.commit().unwrap();
        (db, hub.0, rival.0)
    }

    /// The bounded, paged degree ranking returns exactly what the previous
    /// load-everything-and-sort did: descending degree, ties by ascending
    /// id, `total` from the counters, and the induced edges among the picks.
    #[test]
    fn graph_seed_by_degree_ranks_across_pages_like_a_full_sort() {
        let (db, hub, rival) = paged_graph();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"graph.seed","params":{"plane":"startup","order":"degree","limit":4},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        let ids: Vec<u64> = r["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_u64().unwrap())
            .collect();
        // Brute force over the whole plane, the way the handler used to.
        let plane = db.plane("startup").unwrap();
        let mut expected: Vec<(u64, usize)> = plane
            .query()
            .scan_all()
            .ids()
            .unwrap()
            .into_iter()
            .map(|id| {
                (
                    id.0,
                    plane
                        .neighbors(id, dr_strange_core::Dir::Both, None)
                        .unwrap()
                        .len(),
                )
            })
            .collect();
        expected.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let expected: Vec<u64> = expected.into_iter().take(4).map(|(id, _)| id).collect();
        assert_eq!(ids, expected, "{r}");
        assert_eq!(ids[0], hub);
        assert_eq!(ids[1], rival);
        assert_eq!(r["scores"][0]["score"], 5.0);
        assert_eq!(r["total"], crate::methods::SCAN_PAGE + 52);
        assert_eq!(r["truncated"], true);
        // A label filter narrows both the ranking and the counter-backed total.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"graph.seed","params":{"plane":"startup","order":"degree","label":"Hub"},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(r["total"], 2);
        assert_eq!(r["truncated"], false);
    }

    /// A limit no memory could hold seeds every node there is.
    #[test]
    fn graph_seed_by_degree_takes_any_limit() {
        let (db, ..) = paged_graph();
        for limit in [u64::MAX, 1 << 40] {
            let resp = call(
                &db,
                &format!(
                    r#"{{"jsonrpc":"2.0","method":"graph.seed","params":{{"plane":"startup","order":"degree","label":"Hub","limit":{limit}}},"id":1}}"#
                ),
            )
            .unwrap();
            assert_eq!(resp["result"]["nodes"].as_array().unwrap().len(), 2);
        }
    }

    /// A text match on the last page, for a node and for an edge: the paged
    /// scan reaches both, and reports the plane's full size as `total`.
    #[test]
    fn plane_find_reaches_a_match_past_the_first_page() {
        let (db, _hub, rival) = paged_graph();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"rival"},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["nodes"].as_array().unwrap().len(), 1, "{r}");
        assert_eq!(r["nodes"][0]["id"], rival);
        assert_eq!(r["total"], crate::methods::SCAN_PAGE + 52);
        assert_eq!(r["truncated"], false);
        // Edge search by type: no node is called "spoke", so the node pass
        // walks the whole plane and the edge pass follows it over every page
        // — five SPOKE edges from the hub, five from rival on the last page.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"spoke","limit":10},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["nodes"].as_array().unwrap().len(), 0);
        assert_eq!(r["edges"].as_array().unwrap().len(), 10, "{r}");
        assert_eq!(r["truncated"], true);
        // The node pass stops on page one at its first hit; the edge pass
        // still walks every page (nothing matches, and nothing is missed).
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"leaf-0","limit":1},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(r["nodes"][0]["external_key"], "leaf-0");
        assert_eq!(r["edges"].as_array().unwrap().len(), 0);
        assert_eq!(r["truncated"], true);
    }

    /// The edge pass is bounded by nodes visited, not only by edges examined:
    /// on a plane of leaves past the cap, a needle matching no edge inside
    /// the cap stops there and reports `truncated`, rather than looking up
    /// the neighbours of every node. An edge inside the cap is still found.
    #[test]
    fn plane_find_edge_pass_stops_at_the_node_cap() {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let mut txn = plane.write().unwrap();
        let first = txn
            .create_node_with_key("first", &["Leaf"], Properties::new())
            .unwrap();
        let mut last = first;
        for i in 1..=crate::methods::FIND_SCAN_CAP {
            last = txn
                .create_node_with_key(&format!("leaf-{i}"), &["Leaf"], Properties::new())
                .unwrap();
        }
        // One SPOKE inside the cap, one from the node just past it.
        txn.create_edge(first, last, "SPOKE", Properties::new())
            .unwrap();
        txn.create_edge(last, first, "SPOKE", Properties::new())
            .unwrap();
        txn.commit().unwrap();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.find","params":{"plane":"startup","q":"spoke"},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["nodes"].as_array().unwrap().len(), 0);
        assert_eq!(r["edges"].as_array().unwrap().len(), 1, "{r}");
        assert_eq!(r["edges"][0]["src"], first.0);
        assert_eq!(r["truncated"], true);
    }

    /// The export walks ids and reads one record at a time; what it writes
    /// is unchanged: every node line first, then every edge once, the form
    /// `drsg import` reads back.
    #[test]
    fn export_writes_every_node_line_then_every_edge_once() {
        let (db, hub, rival) = paged_graph();
        let ctx = ctx_for(&db);
        let mut out = Vec::new();
        crate::methods::export_plane(&ctx, "startup")
            .unwrap()
            .write_to(&mut out)
            .unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let total = crate::methods::SCAN_PAGE as usize + 52;
        assert_eq!(lines.len(), total + 10);
        assert!(
            lines[..total]
                .iter()
                .all(|l| l.get("external_key").is_some())
        );
        let edges = &lines[total..];
        assert!(edges.iter().all(|l| l["type"] == "SPOKE"));
        assert_eq!(edges.iter().filter(|l| l["src"] == hub).count(), 5);
        assert_eq!(edges.iter().filter(|l| l["src"] == rival).count(), 5);
        let mut ids: Vec<u64> = edges.iter().map(|l| l["id"].as_u64().unwrap()).collect();
        ids.dedup();
        assert_eq!(ids.len(), 10, "each edge once");
    }

    #[test]
    fn graph_expand_returns_neighbor_and_edge() {
        let (db, alice, bob) = seeded_graph();
        let body = format!(
            r#"{{"jsonrpc":"2.0","method":"graph.expand","params":{{"plane":"startup","id":{alice},"direction":"out"}},"id":1}}"#
        );
        let resp = call(&db, &body).unwrap();
        let r = &resp["result"];
        assert_eq!(r["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(r["nodes"][0]["id"], bob);
        assert_eq!(r["edges"].as_array().unwrap().len(), 1);
        assert_eq!(r["total"], 1);
    }

    #[test]
    fn plane_algo_pagerank_ranks_and_counts() {
        let (db, _alice, bob) = seeded_graph();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.algo","params":{"plane":"startup","algo":"pagerank"},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["algo"], "pagerank");
        assert_eq!(r["count"], 2);
        // bob (the edge target) outranks alice, so it's first.
        assert_eq!(r["results"][0]["id"], bob);
        assert!(r["results"][0]["score"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn plane_algo_shortest_path_finds_route() {
        let (db, alice, bob) = seeded_graph();
        let body = format!(
            r#"{{"jsonrpc":"2.0","method":"plane.algo","params":{{"plane":"startup","algo":"shortest_path","src":{alice},"dst":{bob}}},"id":1}}"#
        );
        let resp = call(&db, &body).unwrap();
        let r = &resp["result"];
        assert_eq!(r["found"], true);
        assert_eq!(r["path"]["cost"], 1.0);
        assert_eq!(r["path"]["nodes"][0], alice);
        assert_eq!(r["path"]["nodes"][1], bob);
    }

    #[test]
    fn plane_algo_shortest_path_requires_endpoints() {
        let (db, _, _) = seeded_graph();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.algo","params":{"plane":"startup","algo":"shortest_path"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32602);
    }

    #[test]
    fn plane_algo_toposort_orders_and_numbers_generations() {
        let (db, alice, bob) = seeded_graph();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.algo","params":{"plane":"startup","algo":"toposort","edge_type":"KNOWS"},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["algo"], "toposort");
        assert_eq!(r["count"], 2);
        assert_eq!(r["results"][0]["id"], alice);
        assert_eq!(r["results"][0]["order"], 0);
        assert_eq!(r["results"][0]["generation"], 0);
        assert_eq!(r["results"][1]["id"], bob);
        assert_eq!(r["results"][1]["generation"], 1);
    }

    #[test]
    fn plane_algo_toposort_refuses_a_cyclic_plane() {
        let (db, alice, bob) = seeded_graph();
        let plane = db.plane("startup").unwrap();
        let mut txn = plane.write().unwrap();
        txn.create_edge(
            dr_strange_core::NodeId(bob),
            dr_strange_core::NodeId(alice),
            "KNOWS",
            Properties::new(),
        )
        .unwrap();
        txn.commit().unwrap();

        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.algo","params":{"plane":"startup","algo":"toposort"},"id":1}"#,
        )
        .unwrap();
        // An application-level fact about the graph, not a malformed call.
        assert_eq!(err_code(&resp), -32000);
        let msg = resp["error"]["message"].as_str().unwrap();
        assert!(msg.contains("on a cycle"), "{msg}");
    }

    #[test]
    fn plane_algo_cycles_answers_the_dag_question_both_ways() {
        let (db, alice, bob) = seeded_graph();
        // alice -> bob and nothing back: a DAG.
        let dag = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.algo","params":{"plane":"startup","algo":"cycles"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(dag["result"]["count"], 0);
        assert_eq!(dag["result"]["results"].as_array().unwrap().len(), 0);

        let plane = db.plane("startup").unwrap();
        let mut txn = plane.write().unwrap();
        txn.create_edge(
            dr_strange_core::NodeId(bob),
            dr_strange_core::NodeId(alice),
            "KNOWS",
            Properties::new(),
        )
        .unwrap();
        txn.commit().unwrap();

        let found = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.algo","params":{"plane":"startup","algo":"cycles","limit":1},"id":1}"#,
        )
        .unwrap();
        let r = &found["result"];
        assert_eq!(r["algo"], "cycles");
        assert_eq!(r["count"], 1);
        // The witness closes the loop: alice, bob, alice.
        assert_eq!(
            r["results"][0]["cycle"],
            serde_json::json!([alice, bob, alice])
        );

        // Looking for none must not answer `count: 0`, which says DAG.
        let none = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.algo","params":{"plane":"startup","algo":"cycles","limit":0},"id":1}"#,
        )
        .unwrap();
        assert!(
            none["result"].is_null() && !none["error"].is_null(),
            "{none}"
        );
    }

    #[test]
    fn plane_algo_unknown_name_is_invalid_params() {
        let (db, _, _) = seeded_graph();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.algo","params":{"plane":"startup","algo":"bogus"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32602);
    }

    #[test]
    fn plane_hybrid_keyword_and_graph_channels() {
        use dr_strange_core::{Language, PropDesc, PropValue};

        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let d2 = {
            let mut txn = plane.write().unwrap();
            let mk = |body: &str| -> Properties {
                [(
                    "body".to_string(),
                    PropDesc::new(PropValue::Str(body.into())),
                )]
                .into_iter()
                .collect()
            };
            let d0 = txn
                .create_node(&["Doc"], mk("graph databases store data"))
                .unwrap();
            let _d1 = txn
                .create_node(&["Doc"], mk("vector search similarity"))
                .unwrap();
            let d2 = txn
                .create_node(&["Doc"], mk("graph graph graph queries"))
                .unwrap();
            txn.create_edge(d0, d2, "LINKS", Properties::new()).unwrap();
            txn.commit().unwrap();
            d2
        };
        plane
            .ensure_keyword_index("Doc", "body", Language::English)
            .unwrap();

        // Keyword + graph channels (no vector ⇒ no embedding needed).
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.hybrid","params":{"plane":"startup","label":"Doc","q":"graph","keyword_prop":"body","graph_hops":1},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert!(r["count"].as_u64().unwrap() >= 2);
        // The graph-dense doc leads; every hit carries the channel breakdown.
        assert_eq!(r["results"][0]["id"], d2.0);
        assert!(r["results"][0]["channels"]["keyword"].is_number());
    }

    #[test]
    fn plane_indexes_lists_declared_indexes() {
        use dr_strange_core::{Language, Metric, PropDesc, PropValue};

        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut txn = plane.write().unwrap();
            let props: Properties = [
                (
                    "body".to_string(),
                    PropDesc::new(PropValue::Str("graph text".into())),
                ),
                (
                    "emb".to_string(),
                    PropDesc::new(PropValue::Vector(vec![0.0, 1.0])),
                ),
            ]
            .into_iter()
            .collect();
            txn.create_node(&["Doc"], props).unwrap();
            txn.commit().unwrap();
        }
        plane
            .ensure_keyword_index("Doc", "body", Language::English)
            .unwrap();
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();

        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.indexes","params":{"plane":"startup"},"id":1}"#,
        )
        .unwrap();
        let r = &resp["result"];
        assert_eq!(r["keyword"][0]["label"], "Doc");
        assert_eq!(r["keyword"][0]["property"], "body");
        assert_eq!(r["keyword"][0]["language"], "english");
        assert_eq!(r["vector"][0]["property"], "emb");
        assert_eq!(r["vector"][0]["metric"], "l2");
        // The width a client compares its own embeddings against (#112).
        assert_eq!(r["vector"][0]["dim"], 2);
        assert_eq!(r["vector"][0]["mixed"], false);
        // Nothing declared this one's width; the first write set it.
        assert!(r["vector"][0]["declared_dim"].is_null(), "{r}");
    }

    /// `index.ensure` takes the width, and the two numbers it reports back
    /// are not the same question: an index declared 384-wide with nothing in
    /// it holds no width yet, which is exactly the state a caller could not
    /// see before (#123).
    #[test]
    fn index_ensure_declares_a_width_and_holds_writes_to_it() {
        let db = Database::in_memory().unwrap();

        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"index.ensure","params":{"plane":"startup","kind":"vector","label":"Doc","property":"emb","metric":"l2","dim":384},"id":1}"#,
        )
        .unwrap();
        assert_eq!(resp["result"]["dim"], 384, "{resp}");

        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.indexes","params":{"plane":"startup"},"id":2}"#,
        )
        .unwrap();
        let idx = &resp["result"]["vector"][0];
        assert_eq!(idx["declared_dim"], 384, "{idx}");
        assert!(idx["dim"].is_null(), "nothing is in it yet: {idx}");

        // And the declaration is what the write is held to, from the first.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","labels":["Doc"],"properties":{"emb":{"$vector":[0.1,0.2]}}},"id":3}"#,
        )
        .unwrap();
        let msg = resp["error"]["message"].as_str().unwrap_or_default();
        assert!(msg.contains("2-wide"), "{resp}");
        assert!(msg.contains("declared 384-wide"), "{resp}");
        assert_eq!(resp["error"]["code"], -32602, "{resp}");
    }

    /// A caller that omits `dim` is every caller written before this release:
    /// the index is declared with no width and the first write still decides
    /// it, so the new parameter changes nothing until it is sent.
    #[test]
    fn index_ensure_without_a_width_declares_none() {
        let db = Database::in_memory().unwrap();

        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"index.ensure","params":{"plane":"startup","kind":"vector","label":"Doc","property":"emb"},"id":1}"#,
        )
        .unwrap();
        assert!(resp["result"]["dim"].is_null(), "{resp}");

        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","labels":["Doc"],"properties":{"emb":{"$vector":[0.1,0.2]}}},"id":2}"#,
        )
        .unwrap();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.indexes","params":{"plane":"startup"},"id":3}"#,
        )
        .unwrap();
        let idx = &resp["result"]["vector"][0];
        assert_eq!(idx["dim"], 2, "{idx}");
        assert!(idx["declared_dim"].is_null(), "{idx}");
    }

    /// A parameter the server does not know is a mistake, not a default: it
    /// is rejected by name instead of being dropped, so a client that
    /// misspells `properties` or sends a field for the wrong method hears
    /// about it (#113). The five request shapes that flatten `AsOfParams`
    /// cannot be strict — serde forbids the combination — and `plane.query`
    /// below is one of them.
    #[test]
    fn an_unknown_parameter_is_refused_by_name() {
        let db = Database::in_memory().unwrap();

        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","propertys":{"a":1}},"id":1}"#,
        )
        .unwrap();
        let msg = resp["error"]["message"].as_str().unwrap_or_default();
        assert_eq!(resp["error"]["code"], -32602, "{resp}");
        assert!(msg.contains("propertys"), "the field is named: {msg}");

        // The same spelling the issue reported: `label` where the method
        // takes `labels`.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","label":"Doc"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "{resp}");

        // What the method does take is still accepted.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","labels":["Doc"],"properties":{"a":1}},"id":1}"#,
        )
        .unwrap();
        assert!(resp["error"].is_null(), "{resp}");
    }

    /// Builds a plane with one "Doc" node carrying a `width`-wide `emb`, and
    /// declares an L2 vector index over it when `declare`.
    fn plane_with_embedding(width: usize, declare: bool) -> Database {
        use dr_strange_core::{Metric, PropDesc, PropValue};

        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut txn = plane.write().unwrap();
            let props: Properties = [(
                "emb".to_string(),
                PropDesc::new(PropValue::Vector(vec![0.5; width])),
            )]
            .into_iter()
            .collect();
            txn.create_node(&["Doc"], props).unwrap();
            txn.commit().unwrap();
        }
        if declare {
            plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
        }
        db
    }

    fn search_body(label: Option<&str>, query: &[f32]) -> String {
        let label = match label {
            Some(l) => format!(r#","label":"{l}""#),
            None => String::new(),
        };
        let q: Vec<String> = query.iter().map(|v| v.to_string()).collect();
        format!(
            r#"{{"jsonrpc":"2.0","method":"plane.search","params":{{"plane":"startup","property":"emb","query":[{}]{label}}},"id":1}}"#,
            q.join(",")
        )
    }

    /// A query of the wrong width cannot rank against anything in the index,
    /// so it is refused by name instead of answering empty — the silence
    /// issue #112 reported. Both widths appear in the message.
    #[test]
    fn plane_search_refuses_a_query_the_index_width_contradicts() {
        let db = plane_with_embedding(4, true);

        let resp = call(&db, &search_body(Some("Doc"), &[0.1, 0.2])).unwrap();
        let msg = resp["error"]["message"].as_str().unwrap_or_default();
        assert!(msg.contains("2-wide"), "{msg}");
        assert!(msg.contains("4-wide"), "{msg}");
        assert_eq!(resp["error"]["code"], -32602);

        // The same refusal without a label: one index names the property, so
        // the width is still knowable.
        let resp = call(&db, &search_body(None, &[0.1, 0.2])).unwrap();
        assert_eq!(resp["error"]["code"], -32602);

        // The right width is answered, not refused.
        let resp = call(&db, &search_body(Some("Doc"), &[0.5; 4])).unwrap();
        assert!(resp["error"].is_null(), "{resp}");
        assert_eq!(resp["result"].as_array().unwrap().len(), 1);
    }

    /// The write side of the same mistake answers the same code. A width the
    /// index contradicts is the request's own fault wherever it arrives, and
    /// `core_err` maps every core error to -32000, so without the narrower
    /// mapping a client would see -32602 from `plane.search` and -32000 from
    /// `node.create` for one misconfigured embedding model (#123).
    #[test]
    fn a_wrong_width_write_answers_the_same_code_as_a_wrong_width_query() {
        let db = plane_with_embedding(4, true);

        let create = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","labels":["Doc"],"properties":{"emb":{"$vector":[0.1,0.2]}}},"id":1}"#,
        )
        .unwrap();
        assert_eq!(create["error"]["code"], -32602, "{create}");

        // The bulk path `digest.write` takes, where the reporter hit it.
        let bulk = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"digest.write","params":{"plane":"startup","nodes":[{"key":"d1","labels":["Doc"],"properties":{"emb":{"$vector":[0.1,0.2]}}}]},"id":2}"#,
        )
        .unwrap();
        assert_eq!(bulk["error"]["code"], -32602, "{bulk}");

        // `node.update` reaches it through `set_prop`.
        let update = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.update","params":{"plane":"startup","id":1,"set":{"emb":{"$vector":[0.1,0.2]}}},"id":3}"#,
        )
        .unwrap();
        assert_eq!(update["error"]["code"], -32602, "{update}");

        // And an index declared with a width it already contradicts.
        let ensure = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"index.ensure","params":{"plane":"startup","kind":"vector","label":"Doc","property":"emb","metric":"l2","dim":8},"id":4}"#,
        )
        .unwrap();
        assert_eq!(ensure["error"]["code"], -32602, "{ensure}");
    }

    /// No index on the property means no width to contradict: the search runs
    /// on the exact fallback and answers (here: nothing ranks, because the
    /// engine stays total over mixed widths rather than erroring).
    #[test]
    fn plane_search_without_an_index_still_answers() {
        let db = plane_with_embedding(4, false);
        let resp = call(&db, &search_body(Some("Doc"), &[0.1, 0.2])).unwrap();
        assert!(resp["error"].is_null(), "{resp}");
        assert!(resp["result"].is_array(), "{resp}");
    }

    /// `min_score` over the wire: the cache's question answered as `[]`
    /// rather than as a far hit it would have to re-filter against a scale
    /// the reply never states (#124).
    #[test]
    fn plane_search_thresholds_at_min_score() {
        let db = plane_with_embedding(2, true);

        // The one node is [0.5, 0.5]; an orthogonal query cannot clear a
        // floor of 0.5 on the cosine scale. The metric is named because the
        // index is declared `l2` and an omitted one now means that (#124),
        // whose scale is `-distance` — a different floor entirely.
        let refused = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.search","params":{"plane":"startup","property":"emb","label":"Doc","query":[1.0,-1.0],"k":1,"metric":"cosine","min_score":0.5},"id":1}"#,
        )
        .unwrap();
        assert!(refused["error"].is_null(), "{refused}");
        assert_eq!(
            refused["result"].as_array().map(Vec::len),
            Some(0),
            "nothing was near enough: {refused}"
        );

        // The same query without the floor answers the far hit, as before.
        let answered = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.search","params":{"plane":"startup","property":"emb","label":"Doc","query":[1.0,-1.0],"k":1},"id":2}"#,
        )
        .unwrap();
        assert_eq!(answered["result"].as_array().map(Vec::len), Some(1));

        // And a floor the hit clears keeps it.
        let kept = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.search","params":{"plane":"startup","property":"emb","label":"Doc","query":[0.5,0.5],"k":1,"metric":"cosine","min_score":0.9},"id":3}"#,
        )
        .unwrap();
        assert_eq!(kept["result"].as_array().map(Vec::len), Some(1), "{kept}");
    }

    /// An omitted `metric` means the metric the index was declared with, not
    /// cosine (#124). The scales differ — cosine scores `1 - distance`, L2
    /// scores `-distance` — so the old default made the one metric
    /// `plane.indexes` reports the one the search did not use.
    #[test]
    fn an_omitted_metric_is_the_declared_one() {
        // `plane_with_embedding` declares L2 over one [0.5, 0.5] node.
        let db = plane_with_embedding(2, true);

        let l2 = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.search","params":{"plane":"startup","property":"emb","label":"Doc","query":[0.5,0.5],"k":1},"id":1}"#,
        )
        .unwrap();
        let score = l2["result"][0]["score"].as_f64().unwrap();
        assert!(
            score.abs() < 1e-6,
            "an exact match scores 0 on the L2 scale: {l2}"
        );

        // Naming cosine still runs cosine, on any index: exact brute force
        // under another metric is a legitimate ask.
        let cosine = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.search","params":{"plane":"startup","property":"emb","label":"Doc","query":[0.5,0.5],"k":1,"metric":"cosine"},"id":2}"#,
        )
        .unwrap();
        let score = cosine["result"][0]["score"].as_f64().unwrap();
        assert!((score - 1.0).abs() < 1e-6, "cosine scores 1 here: {cosine}");
    }

    /// With nothing declared there is no declaration to read, so cosine stays
    /// the default — the only place it still is.
    #[test]
    fn an_omitted_metric_without_an_index_is_cosine() {
        let db = plane_with_embedding(2, false);
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.search","params":{"plane":"startup","property":"emb","label":"Doc","query":[0.5,0.5],"k":1},"id":1}"#,
        )
        .unwrap();
        let score = resp["result"][0]["score"].as_f64().unwrap();
        assert!((score - 1.0).abs() < 1e-6, "{resp}");
    }

    /// A metric name the server does not know is a mistake, not a default.
    /// It used to score as cosine in silence on all three methods — and on
    /// `index.ensure` it silently *declared* the wrong metric (#124).
    #[test]
    fn an_unknown_metric_is_refused_everywhere_it_is_taken() {
        let db = plane_with_embedding(2, true);

        for (id, body) in [
            (
                1,
                r#"{"jsonrpc":"2.0","method":"plane.search","params":{"plane":"startup","property":"emb","label":"Doc","query":[0.5,0.5],"metric":"nonsense"},"id":1}"#,
            ),
            (
                2,
                r#"{"jsonrpc":"2.0","method":"index.ensure","params":{"plane":"startup","kind":"vector","label":"Doc","property":"emb2","metric":"nonsense"},"id":2}"#,
            ),
        ] {
            let resp = call(&db, body).unwrap();
            assert_eq!(resp["error"]["code"], -32602, "request {id}: {resp}");
            let msg = resp["error"]["message"].as_str().unwrap_or_default();
            assert!(msg.contains("cosine|dot|l2"), "request {id}: {msg}");
        }
    }

    /// A declared index with nothing in it holds no width either, so a query
    /// of any width proceeds.
    #[test]
    fn plane_search_with_an_empty_index_is_not_refused() {
        use dr_strange_core::Metric;

        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
        let resp = call(&db, &search_body(Some("Doc"), &[0.1, 0.2])).unwrap();
        assert!(resp["error"].is_null(), "{resp}");
    }

    #[test]
    fn index_ensure_declares_then_appears_in_plane_indexes() {
        use dr_strange_core::{PropDesc, PropValue};

        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        {
            let mut txn = plane.write().unwrap();
            let props: Properties = [
                (
                    "body".to_string(),
                    PropDesc::new(PropValue::Str("graph text".into())),
                ),
                (
                    "emb".to_string(),
                    PropDesc::new(PropValue::Vector(vec![0.0, 1.0])),
                ),
            ]
            .into_iter()
            .collect();
            txn.create_node(&["Doc"], props).unwrap();
            txn.commit().unwrap();
        }

        // Declare both index kinds via RPC.
        let kw = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"index.ensure","params":{"plane":"startup","label":"Doc","property":"body"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(kw["result"]["kind"], "keyword");
        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"index.ensure","params":{"plane":"startup","label":"Doc","property":"emb","kind":"vector","metric":"l2"},"id":1}"#,
        )
        .unwrap();

        // They now show up in plane.indexes.
        let idx = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.indexes","params":{"plane":"startup"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(idx["result"]["keyword"][0]["property"], "body");
        assert_eq!(idx["result"]["vector"][0]["property"], "emb");
    }

    /// The whole of #114 over the wire: a cache entry written with
    /// `$expires_at` in the properties — no new parameter, no SDK change —
    /// is gone from `node.get`, from a query, and from `plane.search` with
    /// `k = 1` where it is the nearest match. Nothing ran a sweeper.
    #[test]
    fn an_expired_node_is_invisible_over_the_rpc() {
        use dr_strange_core::Metric;

        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
        let past = 1_000_000_000_000i64; // 2001, comfortably expired

        // The exact write a semantic cache makes: the entry, its embedding,
        // and when it stops being usable.
        let resp = call(
            &db,
            &format!(
                r#"{{"jsonrpc":"2.0","method":"node.create","params":{{"plane":"startup","key":"stale","labels":["Doc"],"properties":{{"emb":{{"$vector":[1.0,0.0]}},"$expires_at":{past}}}}},"id":1}}"#
            ),
        )
        .unwrap();
        assert!(resp["error"].is_null(), "{resp}");
        // A live entry that is a worse match for the query below.
        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","key":"live","labels":["Doc"],"properties":{"emb":{"$vector":[0.0,1.0]}}},"id":1}"#,
        )
        .unwrap();

        // Gone from a direct read, by key.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.get","params":{"plane":"startup","key":"stale"},"id":1}"#,
        )
        .unwrap();
        assert!(resp["result"].is_null(), "node.get by key: {resp}");

        // Gone from `plane.search`, with k = 1 and the expired node nearest:
        // the live one is answered, not an empty list.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.search","params":{"plane":"startup","label":"Doc","property":"emb","query":[1.0,0.0],"k":1},"id":1}"#,
        )
        .unwrap();
        let hits = resp["result"].as_array().expect("hits");
        assert_eq!(hits.len(), 1, "{resp}");
        assert_eq!(hits[0]["external_key"], "live");

        // And gone from a query over the plane.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.query","params":{"plane":"startup",
                 "plan":{"source":{"ScanLabel":"Doc"},"steps":[]}},"id":1}"#,
        )
        .unwrap();
        let nodes = resp["result"].as_array().expect("nodes");
        assert_eq!(nodes.len(), 1, "{resp}");
        assert_eq!(nodes[0]["external_key"], "live");
    }

    /// `digest.write` takes the labels it is given, however they are spelled.
    /// It shipped with a single `label`, so a proposal that knew a thing was
    /// both a `Trait` and `External` landed as one or the other — or, if the
    /// caller spelled it `labels` the way `node.create` does, as `Entity`
    /// with no complaint at all (#113). Now `label`, `labels` and
    /// `extra_labels` are unioned in order, and a misspelling is an error.
    #[test]
    fn digest_write_takes_every_spelling_of_a_label() {
        let db = Database::in_memory().unwrap();

        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"digest.write","params":{"plane":"startup","nodes":[
                {"key":"a","labels":["Question"]},
                {"key":"b","label":"Trait","extra_labels":["External"]},
                {"key":"c","label":"Doc","labels":["Doc","Paper"]},
                {"key":"d"}
            ],"edges":[]},"id":1}"#,
        )
        .unwrap();
        assert!(resp["error"].is_null(), "{resp}");
        assert_eq!(resp["result"]["nodes_written"], 4);

        let labels = |key: &str| {
            let resp = call(
                &db,
                &format!(
                    r#"{{"jsonrpc":"2.0","method":"node.get","params":{{"plane":"startup","key":"{key}"}},"id":1}}"#
                ),
            )
            .unwrap();
            resp["result"]["labels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };

        // `labels` alone is honoured — it used to land as "Entity".
        assert_eq!(labels("a"), ["Question"]);
        // Asserted labels survive beside the chosen one, in that order.
        assert_eq!(labels("b"), ["Trait", "External"]);
        // The union keeps order and drops the repeat.
        assert_eq!(labels("c"), ["Doc", "Paper"]);
        // No label at all is still "Entity".
        assert_eq!(labels("d"), ["Entity"]);

        // And a near-miss spelling is refused rather than defaulted.
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"digest.write","params":{"plane":"startup","nodes":[{"key":"e","lables":["Typo"]}],"edges":[]},"id":1}"#,
        )
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "{resp}");
    }

    /// One ReplicaSet of `shop/Deployment/api`, as `kubectl get rs -o json` lists it.
    const ROLLOUT: &str = r#"{"kind": "List", "items": [{"kind": "ReplicaSet",
        "metadata": {"name": "api-a", "namespace": "shop",
          "annotations": {"deployment.kubernetes.io/revision": "1"},
          "labels": {"pod-template-hash": "a"},
          "ownerReferences": [{"kind": "Deployment", "name": "api", "controller": true}]},
        "spec": {"replicas": 1, "template": {"spec": {"containers": [{"image": "ghcr.io/acme/api:sha-1a1b1c1"}]}}},
        "status": {"readyReplicas": 1}}]}"#;

    fn deploys(db: &Database, params: Value) -> Value {
        let body = serde_json::json!({"jsonrpc": "2.0", "method": "ops.deploys", "params": params, "id": 1});
        call(db, &body.to_string()).unwrap()
    }

    /// The method a deploy job calls: a dry run, a write, and a second write
    /// that changes nothing — the import `drsg ops deploys` runs, over the wire.
    #[test]
    fn ops_deploys_imports_an_export_into_the_plane_beside_the_code() {
        let db = Database::in_memory().unwrap();
        db.create_plane("shop", Properties::new()).unwrap();
        let mut params = serde_json::json!({
            "plane": "shop", "format": "k8s", "export": ROLLOUT, "environment": "prod",
        });

        let dry = deploys(&db, params.clone());
        assert!(dry["error"].is_null(), "{dry}");
        assert_eq!(dry["result"]["read"]["events"], 1);
        assert!(dry["result"]["written"].is_null(), "{dry}");
        assert!(dry["result"]["text"].as_str().unwrap().contains("dry run"));
        assert!(db.plane("shop_ops").is_err(), "a dry run created the plane");

        params["apply"] = Value::Bool(true);
        let wrote = deploys(&db, params.clone());
        assert!(wrote["error"].is_null(), "{wrote}");
        assert_eq!(wrote["result"]["plane"], "shop_ops");
        assert_eq!(wrote["result"]["written"]["nodes"], 2, "{wrote}");

        let again = deploys(&db, params);
        assert_eq!(again["result"]["written"]["nodes"], 0, "{again}");
        assert_eq!(
            again["result"]["written"]["rollouts_recorded"], 1,
            "{again}"
        );
    }

    /// What the caller left out, or got wrong, is the caller's: `-32602`.
    #[test]
    fn ops_deploys_refuses_what_the_request_got_wrong() {
        let db = Database::in_memory().unwrap();
        let cases = [
            serde_json::json!({"plane": "shop", "format": "k8s", "export": ROLLOUT}),
            serde_json::json!({"plane": "shop", "format": "k8s", "export": "not json", "environment": "prod"}),
            serde_json::json!({"plane": "shop", "format": "helm", "export": ROLLOUT}),
            serde_json::json!({"plane": "shop", "format": "k8s", "export": ROLLOUT, "env": "prod"}),
        ];
        for params in cases {
            let resp = deploys(&db, params.clone());
            assert_eq!(resp["error"]["code"], -32602, "{params} → {resp}");
        }
        // A code plane the store lacks is the store's answer, and mints no `_ops`.
        let params = serde_json::json!({"plane": "shop", "format": "k8s", "export": ROLLOUT, "environment": "prod", "apply": true});
        assert_eq!(deploys(&db, params)["error"]["code"], -32000);
        assert!(db.plane("shop_ops").is_err());
    }

    // ---- auth gate --------------------------------------------------------

    use crate::auth::{Credentials, SharedToken};

    /// An empty-payload `digest.write` — writes zero nodes/edges, so it reaches
    /// the handler iff the auth gate lets it through.
    const EMPTY_WRITE: &str = r#"{"jsonrpc":"2.0","method":"digest.write","params":{"plane":"startup","nodes":[],"edges":[]},"id":1}"#;

    fn native(bearer: Option<&str>) -> Credentials {
        Credentials {
            bearer: bearer.map(String::from),
            local_ui: false,
        }
    }
    fn browser(bearer: Option<&str>) -> Credentials {
        Credentials {
            bearer: bearer.map(String::from),
            local_ui: true,
        }
    }

    #[test]
    fn write_denied_for_native_client_without_token() {
        let db = seeded();
        let token = SharedToken::new(Some("s3cret".into()));
        let auth = Auth::new(&token, native(None));
        let resp = call_as(&db, &auth, EMPTY_WRITE).unwrap();
        assert_eq!(err_code(&resp), -32001);
    }

    #[test]
    fn write_allowed_with_correct_token() {
        let db = seeded();
        let token = SharedToken::new(Some("s3cret".into()));
        let auth = Auth::new(&token, native(Some("s3cret")));
        let resp = call_as(&db, &auth, EMPTY_WRITE).unwrap();
        // Reaches the handler: a real (empty) write result, not an auth error.
        assert!(resp.get("error").is_none(), "unexpected error: {resp}");
        assert_eq!(resp["result"]["nodes_written"], 0);
    }

    /// Attaching is gated like the other plane-lifecycle writes: a caller with
    /// no credential cannot record one, which is what makes an attachment URL
    /// operator-named rather than caller-named.
    #[test]
    fn attach_is_gated_like_the_other_plane_writes() {
        let db = seeded();
        let token = SharedToken::new(Some("s3cret".into()));
        const ATTACH: &str = r#"{"jsonrpc":"2.0","method":"plane.attach","params":{"plane":"startup","name":"web","url":"http://h:1"},"id":1}"#;

        let denied = call_as(&db, &Auth::new(&token, native(None)), ATTACH).unwrap();
        assert_eq!(err_code(&denied), -32001);

        let ok = call_as(&db, &Auth::new(&token, native(Some("s3cret"))), ATTACH).unwrap();
        assert!(ok.get("error").is_none(), "unexpected error: {ok}");
        assert_eq!(ok["result"]["attached"]["url"], "http://h:1");
    }

    #[test]
    fn reads_are_gated_when_a_token_is_configured() {
        let db = seeded();
        let token = SharedToken::new(Some("s3cret".into()));
        const STATS: &str = r#"{"jsonrpc":"2.0","method":"db.stats","id":1}"#;

        // No credential → even a read is refused.
        let denied = call_as(&db, &Auth::new(&token, native(None)), STATS).unwrap();
        assert_eq!(err_code(&denied), -32001);

        // With the token → the read goes through.
        let ok = call_as(&db, &Auth::new(&token, native(Some("s3cret"))), STATS).unwrap();
        assert_eq!(ok["result"]["nodes"], 1);
    }

    #[test]
    fn native_write_denied_when_no_token_configured() {
        // With no DRSG_TOKEN set, a programmatic client still can't write —
        // only the same-origin browser UI can (see below).
        let db = seeded();
        let open = SharedToken::new(None);
        let auth = Auth::new(&open, native(None));
        let resp = call_as(&db, &auth, EMPTY_WRITE).unwrap();
        assert_eq!(err_code(&resp), -32001);
    }

    #[test]
    fn local_ui_write_allowed_when_no_token_configured() {
        let db = seeded();
        let open = SharedToken::new(None);
        let auth = Auth::new(&open, browser(None));
        let resp = call_as(&db, &auth, EMPTY_WRITE).unwrap();
        assert!(resp.get("error").is_none(), "unexpected error: {resp}");
        assert_eq!(resp["result"]["nodes_written"], 0);
    }

    // ---- granular mutations -----------------------------------------------

    #[test]
    fn node_create_then_get_roundtrips() {
        let db = seeded();
        let created = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","key":"carol","labels":["Person"],"properties":{"age":30}},"id":1}"#,
        )
        .unwrap();
        assert!(
            created.get("error").is_none(),
            "unexpected error: {created}"
        );
        assert_eq!(created["result"]["external_key"], "carol");
        assert_eq!(created["result"]["labels"][0], "Person");

        // The node is now readable, properties intact.
        let got = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.get","params":{"plane":"startup","key":"carol"},"id":2}"#,
        )
        .unwrap();
        assert_eq!(got["result"]["properties"]["age"], 30);
    }

    #[test]
    fn node_create_duplicate_key_conflicts() {
        let db = seeded(); // already has "alice"
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","key":"alice","labels":["Person"]},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32000); // core Conflict → app error
    }

    #[test]
    fn node_update_sets_and_unsets_properties() {
        let db = seeded();
        // Set two props on alice.
        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.update","params":{"plane":"startup","key":"alice","set":{"age":41,"city":"NYC"}},"id":1}"#,
        )
        .unwrap();
        let after_set = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.get","params":{"plane":"startup","key":"alice"},"id":2}"#,
        )
        .unwrap();
        assert_eq!(after_set["result"]["properties"]["age"], 41);
        assert_eq!(after_set["result"]["properties"]["city"], "NYC");

        // Remove one.
        let updated = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.update","params":{"plane":"startup","key":"alice","unset":["city"]},"id":3}"#,
        )
        .unwrap();
        assert!(updated["result"]["properties"].get("city").is_none());
        assert_eq!(updated["result"]["properties"]["age"], 41);
    }

    #[test]
    fn node_delete_cascades_edges_and_reports_presence() {
        let (db, alice, _bob) = seeded_graph(); // alice -KNOWS-> bob
        let body = format!(
            r#"{{"jsonrpc":"2.0","method":"node.delete","params":{{"plane":"startup","id":{alice}}},"id":1}}"#
        );
        let del = call(&db, &body).unwrap();
        assert_eq!(del["result"]["deleted"], true);

        // The node is gone and its edge cascaded away.
        let stats = call(&db, r#"{"jsonrpc":"2.0","method":"db.stats","id":2}"#).unwrap();
        assert_eq!(stats["result"]["nodes"], 1);
        assert_eq!(stats["result"]["edges"], 0);

        // A second delete of the same (now-absent) node is a clean no-op.
        let again = call(&db, &body).unwrap();
        assert_eq!(again["result"]["deleted"], false);
    }

    #[test]
    fn edge_create_and_delete() {
        let db = seeded(); // "alice"
        // Add a second node, then connect them by key.
        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","key":"bob","labels":["Person"]},"id":1}"#,
        )
        .unwrap();
        let edge = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"edge.create","params":{"plane":"startup","src":"alice","dst":"bob","type":"KNOWS"},"id":2}"#,
        )
        .unwrap();
        assert!(edge.get("error").is_none(), "unexpected error: {edge}");
        assert_eq!(edge["result"]["type"], "KNOWS");
        let edge_id = edge["result"]["id"].as_u64().unwrap();

        let body = format!(
            r#"{{"jsonrpc":"2.0","method":"edge.delete","params":{{"plane":"startup","edge":{edge_id}}},"id":3}}"#
        );
        assert_eq!(call(&db, &body).unwrap()["result"]["deleted"], true);
        // Idempotent: gone now.
        assert_eq!(call(&db, &body).unwrap()["result"]["deleted"], false);
    }

    #[test]
    fn edge_create_rejects_unknown_endpoint() {
        let db = seeded(); // only "alice"
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"edge.create","params":{"plane":"startup","src":"alice","dst":"nobody","type":"KNOWS"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32000);
    }

    #[test]
    fn mutations_are_gated_by_auth() {
        // A new write method is denied to a native client when a token is set —
        // the guarded! classification covers the whole family, not just digest.
        let db = seeded();
        let token = SharedToken::new(Some("s3cret".into()));
        let auth = Auth::new(&token, native(None));
        let resp = call_as(
            &db,
            &auth,
            r#"{"jsonrpc":"2.0","method":"node.create","params":{"plane":"startup","key":"x"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32001);
    }

    // ---- plane administration ---------------------------------------------

    #[test]
    fn plane_create_then_listed() {
        let db = seeded();
        let created = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.create","params":{"name":"notes"},"id":1}"#,
        )
        .unwrap();
        assert!(
            created.get("error").is_none(),
            "unexpected error: {created}"
        );
        assert_eq!(created["result"]["name"], "notes");

        let planes = call(&db, r#"{"jsonrpc":"2.0","method":"plane.list","id":2}"#).unwrap();
        assert!(
            planes["result"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "notes")
        );
    }

    /// Attach, list, replace and detach over the RPC — the surface the six
    /// SDKs generate from, which returns the record itself rather than the
    /// line a terminal would print.
    #[test]
    fn plane_attach_records_and_detaches() {
        let db = seeded();
        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.create","params":{"name":"web"},"id":1}"#,
        )
        .unwrap();

        let made = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.attach","params":{"plane":"startup","name":"web"},"id":2}"#,
        )
        .unwrap();
        assert!(made.get("error").is_none(), "{made}");
        assert_eq!(made["result"]["attached"]["name"], "web");
        assert_eq!(made["result"]["attached"]["plane"], "web");
        assert!(made["result"]["attached"]["url"].is_null(), "{made}");
        assert!(made["result"]["replaced"].is_null(), "{made}");

        let listed = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.attachments","params":{"plane":"startup"},"id":3}"#,
        )
        .unwrap();
        assert_eq!(listed["result"]["attachments"].as_array().unwrap().len(), 1);
        assert_eq!(listed["result"]["unreadable"], 0);

        // Attaching the same name again replaces, and says what was there.
        let again = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.attach","params":{"plane":"startup","name":"web","url":"http://h:1","as":"ui"},"id":4}"#,
        )
        .unwrap();
        assert_eq!(again["result"]["attached"]["url"], "http://h:1");
        assert_eq!(again["result"]["attached"]["plane"], "ui");
        assert_eq!(again["result"]["replaced"]["plane"], "web");

        let gone = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.detach","params":{"plane":"startup","name":"web"},"id":5}"#,
        )
        .unwrap();
        assert_eq!(gone["result"]["detached"]["name"], "web");
        // Absent is a clean no-op, as `plane.delete` is.
        let twice = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.detach","params":{"plane":"startup","name":"web"},"id":6}"#,
        )
        .unwrap();
        assert!(twice.get("error").is_none(), "{twice}");
        assert!(twice["result"]["detached"].is_null(), "{twice}");
    }

    /// `both` records the pair in one call, and the reply names both sides.
    #[test]
    fn plane_attach_both_reports_each_side() {
        let db = seeded();
        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.create","params":{"name":"web"},"id":1}"#,
        )
        .unwrap();
        let made = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.attach","params":{"plane":"startup","name":"web","both":true},"id":2}"#,
        )
        .unwrap();
        assert_eq!(made["result"]["back"]["plane"], "web");
        assert_eq!(made["result"]["back"]["attached"]["name"], "startup");

        // A URL has no near side to write, and the refusal says where to run
        // it. -32000, the code `core_err` gives every caller-fault core error.
        let refused = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.attach","params":{"plane":"startup","name":"far","url":"http://h:1","both":true},"id":3}"#,
        )
        .unwrap();
        assert_eq!(err_code(&refused), -32000);
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("run `attach` there"),
            "{refused}"
        );
    }

    #[test]
    fn plane_create_duplicate_conflicts() {
        let db = seeded();
        let resp = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.create","params":{"name":"startup"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32000);
    }

    #[test]
    fn plane_rename_moves_the_name() {
        let db = seeded();
        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.create","params":{"name":"tmp"},"id":1}"#,
        )
        .unwrap();
        let renamed = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.rename","params":{"plane":"tmp","to":"final"},"id":2}"#,
        )
        .unwrap();
        assert_eq!(renamed["result"]["name"], "final");

        let names: Vec<String> = call(&db, r#"{"jsonrpc":"2.0","method":"plane.list","id":3}"#)
            .unwrap()["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"final".to_string()));
        assert!(!names.contains(&"tmp".to_string()));
    }

    #[test]
    fn startup_plane_cannot_be_renamed_or_deleted() {
        let db = seeded();
        let rename = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.rename","params":{"plane":"startup","to":"x"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&rename), -32000);

        let delete = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.delete","params":{"plane":"startup"},"id":2}"#,
        )
        .unwrap();
        assert_eq!(err_code(&delete), -32000);
    }

    #[test]
    fn plane_delete_reports_presence() {
        let db = seeded();
        call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.create","params":{"name":"junk"},"id":1}"#,
        )
        .unwrap();
        let del = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.delete","params":{"plane":"junk"},"id":2}"#,
        )
        .unwrap();
        assert_eq!(del["result"]["deleted"], true);
        // Gone now → clean no-op.
        let again = call(
            &db,
            r#"{"jsonrpc":"2.0","method":"plane.delete","params":{"plane":"junk"},"id":3}"#,
        )
        .unwrap();
        assert_eq!(again["result"]["deleted"], false);
    }

    #[test]
    fn plane_admin_is_gated_by_auth() {
        let db = seeded();
        let token = SharedToken::new(Some("s3cret".into()));
        let auth = Auth::new(&token, native(None));
        let resp = call_as(
            &db,
            &auth,
            r#"{"jsonrpc":"2.0","method":"plane.create","params":{"name":"x"},"id":1}"#,
        )
        .unwrap();
        assert_eq!(err_code(&resp), -32001);
    }

    // ---- OpenRPC schema / surface drift -----------------------------------

    #[test]
    fn dispatch_knows_every_declared_method() {
        let db = seeded();
        for m in METHODS {
            let body = format!(r#"{{"jsonrpc":"2.0","method":"{m}","params":{{}},"id":1}}"#);
            let resp = call(&db, &body).unwrap();
            // The method exists ⇒ never "method not found". It may still error
            // on the empty params (-32602 / -32000), which is fine here.
            assert_ne!(
                err_code_opt(&resp),
                Some(-32601),
                "METHODS lists `{m}` but dispatch doesn't handle it"
            );
        }
        // Sanity: an undeclared name really is not-found.
        let bogus = call(&db, r#"{"jsonrpc":"2.0","method":"no.such.method","id":1}"#).unwrap();
        assert_eq!(err_code(&bogus), -32601);
    }

    #[test]
    fn openrpc_schema_matches_the_declared_surface() {
        let doc: Value = serde_json::from_str(include_str!("../openrpc.json"))
            .expect("openrpc.json must be valid JSON");
        let in_schema: std::collections::BTreeSet<String> = doc["methods"]
            .as_array()
            .expect("openrpc `methods` array")
            .iter()
            .map(|m| m["name"].as_str().expect("method name").to_string())
            .collect();
        let declared: std::collections::BTreeSet<String> =
            METHODS.iter().map(|s| s.to_string()).collect();
        // Both directions: a schema method with no dispatch arm, or a dispatched
        // method missing from the schema, fails here — the SDK contract can't
        // drift from the server.
        assert_eq!(
            in_schema, declared,
            "OpenRPC doc and the dispatch surface disagree"
        );
        // Every method names its tier and every param says whether it is
        // required: the SDK generators read both, and one that is missing
        // becomes a silently wrong signature in six languages.
        for m in doc["methods"].as_array().unwrap() {
            let name = m["name"].as_str().unwrap();
            assert!(
                matches!(m["x-access"].as_str(), Some("read" | "write" | "admin")),
                "`{name}` has no x-access tier"
            );
            for p in m["params"].as_array().unwrap() {
                assert!(
                    p["required"].is_boolean(),
                    "`{name}` param `{}` has no `required`",
                    p["name"]
                );
            }
        }
        // The document's version is the crate's: `rpc.discover` says which
        // server a client is talking to.
        assert_eq!(doc["info"]["version"], env!("CARGO_PKG_VERSION"));
        // Every key `db.stats` answers is a property of the DbStats schema:
        // a field added to the result but not the schema is invisible to
        // every generated SDK.
        let schema_keys: std::collections::BTreeSet<String> =
            doc["components"]["schemas"]["DbStats"]["properties"]
                .as_object()
                .expect("DbStats properties")
                .keys()
                .cloned()
                .collect();
        let db = seeded();
        let resp = call(&db, r#"{"jsonrpc":"2.0","method":"db.stats","id":1}"#).unwrap();
        let answered: std::collections::BTreeSet<String> = resp["result"]
            .as_object()
            .expect("db.stats result object")
            .keys()
            .cloned()
            .collect();
        let missing: Vec<&String> = answered.difference(&schema_keys).collect();
        assert!(
            missing.is_empty(),
            "db.stats answers keys the DbStats schema does not list: {missing:?}"
        );
    }

    #[test]
    fn rpc_discover_returns_the_document() {
        let db = seeded();
        let resp = call(&db, r#"{"jsonrpc":"2.0","method":"rpc.discover","id":1}"#).unwrap();
        assert_eq!(resp["result"]["openrpc"], "1.2.6");
        assert!(resp["result"]["methods"].as_array().unwrap().len() >= 20);
    }

    #[test]
    fn a_batch_past_the_limit_is_refused_whole() {
        let db = seeded();
        let item = r#"{"jsonrpc":"2.0","method":"db.stats","id":1}"#;
        let ok = format!("[{}]", vec![item; MAX_BATCH].join(","));
        assert_eq!(call(&db, &ok).unwrap().as_array().unwrap().len(), MAX_BATCH);
        let over = format!("[{}]", vec![item; MAX_BATCH + 1].join(","));
        let resp = call(&db, &over).unwrap();
        assert_eq!(err_code(&resp), -32600, "{resp}");
        assert!(resp["id"].is_null());
    }

    #[test]
    fn all_notification_batch_yields_nothing() {
        let db = seeded();
        assert!(
            call(
                &db,
                r#"[{"jsonrpc":"2.0","method":"db.stats"},{"jsonrpc":"2.0","method":"plane.list"}]"#,
            )
            .is_none()
        );
    }
}
