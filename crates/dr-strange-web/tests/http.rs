//! End-to-end smoke test: spin up a real `drsg serve` on an ephemeral port and
//! drive it over HTTP — the embedded SPA on `/` and JSON-RPC on `/rpc`. The
//! protocol rules themselves are unit-tested in `rpc.rs`; this proves the axum
//! wiring, the blocking-task bridge, and the embedded assets all hang
//! together.

use std::net::SocketAddr;
use std::time::Duration;

use dr_strange_core::{Database, Properties};
use serde_json::{Value, json};

/// Serves `db` with `opts` on a thread, on a port the OS picks, and returns
/// the address it bound: a port picked first and bound later can be taken by
/// another test's server in between.
fn serve_on_any_port(db: Database, mut opts: dr_strange_web::ServeOptions) -> SocketAddr {
    let (tx, rx) = std::sync::mpsc::channel();
    opts.addr = "127.0.0.1:0".parse().unwrap();
    opts.on_bound = Some(Box::new(move |addr| {
        let _ = tx.send(addr);
    }));
    std::thread::spawn(move || {
        dr_strange_web::serve(db, None, opts).unwrap();
    });
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .expect("the server never bound")
}

fn spawn_server() -> SocketAddr {
    let db = Database::in_memory().unwrap();
    let plane = db.plane("startup").unwrap();
    let mut txn = plane.write().unwrap();
    txn.create_node_with_key("alice", &["Person"], Properties::new())
        .unwrap();
    txn.commit().unwrap();

    serve_on_any_port(
        db,
        dr_strange_web::ServeOptions {
            ..Default::default()
        },
    )
}

/// A read/write RPC as the browser UI makes it: same-origin, so the no-token
/// local-UI fallback authorizes it (the whole surface is authenticated now).
async fn rpc(client: &reqwest::Client, base: &str, method: &str, params: Value) -> Value {
    client
        .post(format!("{base}/rpc"))
        .header("origin", base)
        .json(&json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// Poll `base` until the server is listening (or give up after ~2 s).
async fn wait_ready(client: &reqwest::Client, base: &str) {
    for _ in 0..80 {
        if client.get(base).send().await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server never started listening");
}

/// The page `/` serves: the defensive headers, a Content-Security-Policy the
/// built bundle satisfies, and no inline script — which is what lets
/// `script-src 'self'` hold.
async fn assert_dashboard(client: &reqwest::Client, base: &str) {
    let index = client.get(base).send().await.unwrap();
    assert!(index.status().is_success());
    assert_eq!(index.headers()["x-content-type-options"], "nosniff");
    assert_eq!(index.headers()["x-frame-options"], "DENY");
    let csp = index.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(csp.starts_with("default-src 'self'"), "{csp}");
    assert!(csp.contains("script-src 'self';"), "{csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    let html = index.text().await.unwrap();
    assert!(html.contains("<div id=\"app\">") || html.contains("dr-strange"));
    assert!(
        !html.contains("<script>"),
        "inline script under script-src 'self': {html}"
    );
}

#[tokio::test]
async fn serves_dashboard_and_rpc() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    assert_dashboard(&client, &base).await;

    // /health is an unauthenticated liveness probe — no Origin, no token.
    let health = client.get(format!("{base}/health")).send().await.unwrap();
    assert!(health.status().is_success());
    let health = health.json::<Value>().await.unwrap();
    assert_eq!(health["status"], "ok");
    // It also says which process answered, which is how `drsg init --rebuild`
    // finds the server holding this repository's database.
    assert_eq!(health["pid"], std::process::id());

    // JSON-RPC: db.stats reflects the seeded node.
    let stats = rpc(&client, &base, "db.stats", Value::Null).await;
    assert_eq!(stats["result"]["nodes"], 1);
    // The maintenance slot is always present (null on a healthy store), so a
    // client can distinguish "fine" from "a server too old to report it".
    assert!(
        stats["result"]
            .as_object()
            .unwrap()
            .contains_key("maintenance_error")
    );
    assert!(stats["result"]["maintenance_error"].is_null());

    // plane.list surfaces the startup plane.
    let planes = rpc(&client, &base, "plane.list", Value::Null).await;
    assert!(
        planes["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "startup")
    );

    // Unknown method → JSON-RPC method-not-found.
    let miss = rpc(&client, &base, "does.not.exist", Value::Null).await;
    assert_eq!(miss["error"]["code"], -32601);

    // SPA fallback: an unknown non-API path returns index.html, not 404.
    let deep = client
        .get(format!("{base}/planes/xyz"))
        .send()
        .await
        .unwrap();
    assert!(deep.status().is_success());

    // /digest/extract accepts an upload well past axum's 2 MiB default limit —
    // real PDFs are larger, and the old default 413'd them (with a non-JSON
    // body) before the handler ran. 5 MiB of plain text extracts as UTF-8.
    // The response is newline-delimited JSON (progress lines then the result);
    // a .txt has no progress, so the final line carries {chars,text}.
    let big = "a".repeat(5 * 1024 * 1024);
    let extract = client
        .post(format!("{base}/digest/extract?name=big.txt"))
        .header("origin", &base) // authenticated like the browser UI
        .body(big.clone())
        .send()
        .await
        .unwrap();
    assert!(extract.status().is_success(), "large upload was rejected");
    let ndjson = extract.text().await.unwrap();
    let last = ndjson.lines().rfind(|l| !l.trim().is_empty()).unwrap();
    let body: Value = serde_json::from_str(last).unwrap();
    assert_eq!(body["chars"], big.len());

    // /cypher compiles an openCypher-subset query and runs it; same-origin auth
    // like the browser UI. The seeded graph has one Person, "alice".
    let cy = client
        .post(format!("{base}/cypher?plane=startup"))
        .header("origin", &base)
        .body("MATCH (n:Person) RETURN n")
        .send()
        .await
        .unwrap();
    assert!(cy.status().is_success());
    let cyv: Value = cy.json().await.unwrap();
    assert_eq!(cyv["count"], 1);
    assert_eq!(cyv["nodes"][0]["external_key"], "alice");

    // A projecting query answers with a table, not a subgraph.
    let table = client
        .post(format!("{base}/cypher?plane=startup"))
        .header("origin", &base)
        .body("MATCH (n:Person) RETURN key(n) AS who, count(*) AS n")
        .send()
        .await
        .unwrap();
    assert!(table.status().is_success());
    let tv: Value = table.json().await.unwrap();
    assert_eq!(tv["columns"], serde_json::json!(["who", "n"]));
    assert_eq!(tv["rows"], serde_json::json!([["alice", 1]]));

    // A malformed query is a 400 with the parser's message, not a panic.
    let bad = client
        .post(format!("{base}/cypher?plane=startup"))
        .header("origin", &base)
        .body("MATCH (n)")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);

    // A CREATE write mutates the plane and returns its change-counts.
    let created = client
        .post(format!("{base}/cypher?plane=startup"))
        .header("origin", &base)
        .body(r#"CREATE (w:Widget {key:"w1"})"#)
        .send()
        .await
        .unwrap();
    assert!(created.status().is_success());
    let cv: Value = created.json().await.unwrap();
    assert_eq!(cv["write"], true);
    assert_eq!(cv["nodes_created"], 1);
    // …and it's really there.
    let got = rpc(
        &client,
        &base,
        "node.get",
        json!({ "plane": "startup", "key": "w1" }),
    )
    .await;
    assert_eq!(got["result"]["external_key"], "w1");
}

/// The auth gate, exercised over the real HTTP wiring (the header →
/// [`Credentials`] extraction + Origin guard live in the server layer, not in
/// the pure dispatcher). This server has no `DRSG_TOKEN`, so the *entire*
/// surface — reads included — is reachable only from the same-origin browser
/// UI; a native client (no Origin) is refused everywhere.
#[tokio::test]
async fn auth_gate_over_http() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    let post = |body: Value, origin: Option<&'static str>| {
        let mut req = client.post(format!("{base}/rpc")).json(&body);
        if let Some(o) = origin {
            req = req.header("origin", o);
        }
        req.send()
    };
    let write = json!({
        "jsonrpc": "2.0", "method": "digest.write",
        "params": { "plane": "startup", "nodes": [], "edges": [] }, "id": 1,
    });
    let read = json!({ "jsonrpc": "2.0", "method": "db.stats", "id": 2 });

    // 1. Native client (no Origin), no token → EVERY method denied (-32001),
    //    reads too. Programmatic access requires DRSG_TOKEN.
    let denied_write: Value = post(write.clone(), None)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(denied_write["error"]["code"], -32001, "native write denied");
    let denied_read: Value = post(read.clone(), None)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        denied_read["error"]["code"], -32001,
        "native read denied too"
    );

    // 2. Same-origin browser (loopback Origin) → the local-UI fallback allows it.
    let ok_read: Value = post(read.clone(), Some("http://127.0.0.1"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok_read["result"]["nodes"], 1);
    let ok_write: Value = post(write.clone(), Some("http://127.0.0.1"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        ok_write.get("error").is_none(),
        "unexpected error: {ok_write}"
    );
    assert_eq!(ok_write["result"]["nodes_written"], 0);

    // 3. Cross-origin browser → refused at the Origin guard (403), for reads
    //    and writes alike — a malicious page can neither mutate nor snoop.
    let forbidden_write = post(write, Some("https://evil.example.com")).await.unwrap();
    assert_eq!(forbidden_write.status(), reqwest::StatusCode::FORBIDDEN);
    let forbidden_read = post(read, Some("https://evil.example.com")).await.unwrap();
    assert_eq!(forbidden_read.status(), reqwest::StatusCode::FORBIDDEN);
}

/// `digest.write` must never take a key that is already bound in the plane.
///
/// It writes through the bulk path, which stamps the external-key index
/// unconditionally — so before this was gated, a proposal naming an existing
/// entity overwrote that index entry and left the original node reachable only
/// by id. Every `key(...)` read against it then came back empty while the data
/// sat there untouched — observed in practice, on nodes an application
/// addressed by key, with no error and no log line to notice it by.
///
/// Skipping is the contract, not failing: a distillation proposes every entity
/// as new, so naming something already known is the normal case. The edge is
/// still written and must land on the *original* node.
#[tokio::test]
async fn digest_write_never_shadows_an_existing_key() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    let created = rpc(
        &client,
        &base,
        "node.create",
        json!({ "plane": "startup", "key": "proj", "labels": ["Project"],
                "properties": { "path": "/keep/me" } }),
    )
    .await;
    let original = created["result"]["id"].as_u64().unwrap();

    // A proposal that re-proposes `proj`, names it twice, and hangs a new node
    // off it — exactly the shape digest.run emits with `link: false`.
    let w = rpc(
        &client,
        &base,
        "digest.write",
        json!({
            "plane": "startup",
            "nodes": [
                { "key": "proj",  "label": "Project", "properties": { "path": "/overwritten" } },
                { "key": "proj",  "label": "Project", "properties": {} },
                { "key": "fresh", "label": "Note",    "properties": {} }
            ],
            "edges": [ { "src": "fresh", "dst": "proj", "type": "ABOUT" } ],
        }),
    )
    .await["result"]
        .clone();

    assert_eq!(
        w["nodes_written"], 1,
        "only the genuinely new node is written"
    );
    assert_eq!(w["nodes_skipped"], 2, "the taken key, twice over");
    assert_eq!(
        w["skipped_keys"],
        json!(["proj", "proj"]),
        "skips are reported, not silent"
    );
    assert_eq!(w["edges_written"], 1, "the edge still lands");

    // The key still resolves to the node that owned it, properties intact.
    let got = rpc(
        &client,
        &base,
        "node.get",
        json!({ "plane": "startup", "key": "proj" }),
    )
    .await;
    assert_eq!(got["result"]["id"], original, "key must not have moved");
    assert_eq!(
        got["result"]["properties"]["path"], "/keep/me",
        "not overwritten"
    );

    // …and the edge attached to that original node, not to a second one.
    let n = rpc(
        &client,
        &base,
        "plane.cypher",
        json!({
            "plane": "startup",
            "query": "MATCH (p:Project)<-[:ABOUT]-(x) WHERE key(p) = $k RETURN x",
            "params": { "k": "proj" },
        }),
    )
    .await;
    assert_eq!(
        n["result"]["nodes"].as_array().unwrap().len(),
        1,
        "edge onto a skipped key must resolve to the node already there"
    );
}

/// `on_conflict: "update"` is the other half: the caller who *does* mean to
/// revise what is already known says so, and the node is revised in place —
/// keeping its id, so everything already pointing at it still does. The
/// default stays `skip`, so the test above and this one are the two contracts.
#[tokio::test]
async fn digest_write_can_update_an_existing_key_without_moving_it() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    let created = rpc(
        &client,
        &base,
        "node.create",
        json!({ "plane": "startup", "key": "proj", "labels": ["Project"],
                "properties": { "path": "/before", "keep": "me" } }),
    )
    .await;
    let original = created["result"]["id"].as_u64().unwrap();

    let w = rpc(
        &client,
        &base,
        "digest.write",
        json!({
            "plane": "startup",
            "on_conflict": "update",
            "nodes": [
                { "key": "proj",  "label": "Project", "properties": { "path": "/after" } },
                { "key": "fresh", "label": "Note",    "properties": {} }
            ],
            "edges": [ { "src": "fresh", "dst": "proj", "type": "ABOUT" } ],
        }),
    )
    .await["result"]
        .clone();

    assert_eq!(w["nodes_written"], 1, "only `fresh` is new");
    assert_eq!(w["nodes_updated"], 1);
    assert_eq!(w["updated_keys"], json!(["proj"]));
    assert_eq!(
        w["nodes_skipped"], 0,
        "an updated key was not skipped, and must not be reported as one"
    );

    let got = rpc(
        &client,
        &base,
        "node.get",
        json!({ "plane": "startup", "key": "proj" }),
    )
    .await;
    assert_eq!(got["result"]["id"], original, "the id did not move");
    assert_eq!(got["result"]["properties"]["path"], "/after", "revised");
    assert_eq!(
        got["result"]["properties"]["keep"], "me",
        "a property the proposal omitted is left alone — absence is not a deletion"
    );
}

/// Completion reads the plane it will run against: the labels it holds, the
/// edges between them, the properties they carry — none of which an editor
/// could know on its own.
#[tokio::test]
async fn completes_a_query_against_the_planes_own_shape() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    let cypher = |query: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let res = client
                .post(format!("{base}/cypher?plane=startup"))
                .header("origin", &base)
                .body(query)
                .send()
                .await
                .unwrap();
            assert!(res.status().is_success(), "{query}: {}", res.status());
        }
    };
    let complete = |prefix: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let res = client
                .post(format!("{base}/cypher/complete?plane=startup"))
                .header("origin", &base)
                .body(prefix)
                .send()
                .await
                .unwrap();
            assert!(res.status().is_success(), "{prefix}: {}", res.status());
            res.json::<Value>().await.unwrap()
        }
    };

    // A shape worth completing against.
    cypher(r#"CREATE (a:Person {key:"bob", city:"Oslo"})-[:KNOWS]->(b:Person {key:"carol"})"#)
        .await;

    let c = complete("MATCH ").await;
    assert_eq!(c["best"], "(n:Person)");
    assert_eq!(c["expects"], "node");
    assert_eq!(c["about"], "a node to match");
    assert_eq!(c["suggestions"][0]["kind"], "snippet");
    assert_eq!(c["suggestions"][0]["detail"], "3 nodes");

    let c = complete("MATCH (n:Person) ").await;
    assert_eq!(c["best"], "-[:KNOWS]->(m:Person)");
    assert_eq!(c["about"], "what a Person connects to");

    // Half a hop is completed with the punctuation it is still missing.
    let c = complete("MATCH (n:Person)<-").await;
    assert_eq!(c["best"], "[:KNOWS]-(m:Person)");
    assert_eq!(c["about"], "what reaches a Person");

    // A property the plane actually holds, on the label the variable was
    // declared with.
    let c = complete("MATCH (n:Person) WHERE n.").await;
    assert_eq!(c["best"], "city");
    assert_eq!(c["about"], "properties of n, a Person");
    assert_eq!(c["suggestions"][0]["kind"], "property");

    // Half a word is completed from where it left off.
    let c = complete("MATCH (n:Per").await;
    assert_eq!(c["best"], "son)");
    assert_eq!(c["word"], "Per");

    // The vocabulary is cached, so it has to notice the plane moving: a label
    // written after the first completion still shows up in the next.
    cypher(r#"CREATE (r:Robot {key:"r2"})"#).await;
    let c = complete("MATCH ").await;
    let texts: Vec<&str> = c["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["text"].as_str().unwrap())
        .collect();
    assert!(texts.contains(&"(n:Robot)"), "{texts:?}");

    // A label that starts with a vowel is read out with the article that
    // fits it.
    cypher(r#"CREATE (i:Item {key:"i1"})"#).await;
    let c = complete("MATCH (n:Item) ").await;
    assert_eq!(c["about"], "what an Item connects to");

    // A plane that does not exist is a mistake worth reporting, not an empty
    // list.
    let res = client
        .post(format!("{base}/cypher/complete?plane=ghost"))
        .header("origin", &base)
        .body("MATCH ")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
}

/// A query result carries no embeddings: the dashboard renders none, and a
/// plane whose nodes each hold a thousand floats answers a three-thousand-node
/// query in tens of megabytes of numbers nobody reads.
#[tokio::test]
async fn a_query_result_elides_the_vectors_nobody_renders() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    rpc(
        &client,
        &base,
        "node.create",
        json!({ "plane": "startup", "key": "vec", "labels": ["Doc"],
                "properties": { "title": "a doc", "embedding": { "$vector": [1.0, 2.0, 3.0] } } }),
    )
    .await;

    let res = client
        .post(format!("{base}/cypher?plane=startup"))
        .header("origin", &base)
        .body("MATCH (n:Doc) RETURN n")
        .send()
        .await
        .unwrap();
    let out: Value = res.json().await.unwrap();
    let props = &out["nodes"][0]["properties"];
    assert_eq!(
        props["embedding"], "$vector(3 dims, omitted)",
        "the vector is a marker, not its floats: {props}"
    );
    assert_eq!(props["title"], "a doc", "everything else is untouched");

    // A projection asks for the embedding by name, and gets the same answer:
    // the column is a marker, not a thousand floats in a table cell.
    let projected: Value = client
        .post(format!("{base}/cypher?plane=startup"))
        .header("origin", &base)
        .body("MATCH (n:Doc) RETURN key(n), n.embedding, n.title")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        projected["rows"][0][1], "$vector(3 dims, omitted)",
        "a projected vector is a marker: {}",
        projected["rows"][0]
    );
    assert_eq!(projected["rows"][0][2], "a doc", "the rest is untouched");

    // And the button on that cell asks the same query back for its one row,
    // with the vectors left in — the only way to an embedding a projection
    // gives no node to ask about.
    let one: Value = client
        .post(format!(
            "{base}/cypher?plane=startup&offset=0&limit=1&lean=false"
        ))
        .header("origin", &base)
        .body("MATCH (n:Doc) RETURN key(n), n.embedding, n.title")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        one["rows"][0][1]["$vector"],
        json!([1.0, 2.0, 3.0]),
        "asked for, the column is its floats"
    );
    assert_eq!(one["rows"].as_array().unwrap().len(), 1, "one row, not all");

    // Every other read says the same, unasked.
    let got = rpc(
        &client,
        &base,
        "node.get",
        json!({ "plane": "startup", "key": "vec" }),
    )
    .await;
    assert_eq!(
        got["result"]["properties"]["embedding"],
        "$vector(3 dims, omitted)"
    );

    // And `lean: false` is the one way to the floats — the click behind the
    // dashboard's "show vector" button.
    let whole = rpc(
        &client,
        &base,
        "node.get",
        json!({ "plane": "startup", "key": "vec", "lean": false }),
    )
    .await;
    assert_eq!(
        whole["result"]["properties"]["embedding"]["$vector"],
        json!([1.0, 2.0, 3.0]),
        "asked for, the embedding is itself"
    );
}

/// A query answers with as many rows as it matches; the page shows a
/// screenful, and says what it is a screenful of.
#[tokio::test]
async fn a_query_result_comes_a_page_at_a_time() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    for i in 0..7 {
        rpc(
            &client,
            &base,
            "node.create",
            json!({ "plane": "startup", "key": format!("d{i}"), "labels": ["Doc"],
                    "properties": { "n": i } }),
        )
        .await;
    }

    let page = |offset: usize, limit: usize| {
        let client = client.clone();
        let base = base.clone();
        async move {
            client
                .post(format!(
                    "{base}/cypher?plane=startup&offset={offset}&limit={limit}"
                ))
                .header("origin", &base)
                .body("MATCH (n:Doc) RETURN n")
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    let first = page(0, 3).await;
    assert_eq!(
        first["nodes"].as_array().unwrap().len(),
        3,
        "a page of three"
    );
    assert_eq!(first["total"], 7, "of seven");
    assert_eq!(first["offset"], 0);

    let last = page(6, 3).await;
    assert_eq!(
        last["nodes"].as_array().unwrap().len(),
        1,
        "the tail is what is left, not an error"
    );
    assert_eq!(last["total"], 7);
    assert_eq!(last["offset"], 6);

    // Past the end is an empty page, not a failure.
    let beyond = page(99, 3).await;
    assert_eq!(beyond["nodes"].as_array().unwrap().len(), 0);
    assert_eq!(beyond["total"], 7);

    // A projection pages the same way, and still says how many rows there were.
    let table: Value = client
        .post(format!("{base}/cypher?plane=startup&offset=2&limit=2"))
        .header("origin", &base)
        .body("MATCH (n:Doc) RETURN n.n AS n ORDER BY n.n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        table["rows"],
        json!([[2], [3]]),
        "the third and fourth rows"
    );
    assert_eq!(table["total"], 7);
    assert_eq!(table["offset"], 2);
}

/// A pattern reaches the same node through every path that lands on it. The
/// answer is a subgraph, so the node comes once — and the table that renders
/// it is keyed, so a repeat is not untidy but fatal: the render aborts and the
/// page sits on "Running…" with no result and no error.
#[tokio::test]
async fn a_node_reached_many_ways_comes_back_once() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    // One function, called by three unresolved references.
    let cypher = |query: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let res = client
                .post(format!("{base}/cypher?plane=startup"))
                .header("origin", &base)
                .body(query)
                .send()
                .await
                .unwrap();
            assert!(res.status().is_success(), "{query}: {}", res.status());
            res.json::<Value>().await.unwrap()
        }
    };
    cypher(r#"CREATE (f:Function {key:"f"})"#).await;
    for u in ["u1", "u2", "u3"] {
        let q = format!(r#"MATCH (f:Function) CREATE (f)-[:CALLS]->(u:Ref {{key:"{u}"}})"#);
        client
            .post(format!("{base}/cypher?plane=startup"))
            .header("origin", &base)
            .body(q)
            .send()
            .await
            .unwrap();
    }

    let out = cypher("MATCH (n:Ref)<-[:CALLS]-(m:Function) RETURN m").await;
    let nodes = out["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1, "three matches, one function: {nodes:?}");
    assert_eq!(out["total"], 1, "and the count paging reports is of nodes");
    assert_eq!(out["count"], 1);
}

/// A history is of what ran, and only of what ran. A query that failed to
/// parse, or failed against the plane, is not something to offer back to the
/// reader as a thing they once did — so the record is written after the rows
/// come out, not after the parse succeeds.
#[tokio::test]
async fn the_history_holds_the_queries_that_ran() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    let run = |query: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            client
                .post(format!("{base}/cypher?plane=startup"))
                .header("origin", &base)
                .body(query)
                .send()
                .await
                .unwrap()
        }
    };
    let history = || {
        let client = client.clone();
        let base = base.clone();
        async move {
            client
                .get(format!("{base}/cypher/history"))
                .header("origin", &base)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    assert_eq!(history().await, json!([]), "nothing has run yet");

    assert!(
        run(r#"CREATE (a:Doc {key:"a"})"#)
            .await
            .status()
            .is_success()
    );
    assert!(run("MATCH (n:Doc) RETURN n").await.status().is_success());
    assert!(
        run("MATCH (n:Doc) RETURN n.title AS t")
            .await
            .status()
            .is_success(),
        "a projection runs too"
    );

    // Two that never ran: one the parser rejects, one the plane does.
    assert!(!run("MATCH (n:Doc) RETUR n").await.status().is_success());
    assert!(
        !run("MATCH (n:Doc) WHERE n.x >< 1 RETURN n")
            .await
            .status()
            .is_success()
    );

    let rows = history().await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 3, "three ran, two did not: {rows:?}");
    assert_eq!(
        rows[0]["query"], "MATCH (n:Doc) RETURN n.title AS t",
        "newest first"
    );
    assert_eq!(rows[2]["query"], r#"CREATE (a:Doc {key:"a"})"#);
    assert_eq!(rows[0]["plane"], "startup", "each says where it ran");
    assert!(rows[0]["at"].as_i64().unwrap() > 0, "and when");

    history_is_addressable(&client, &base, rows).await;
}

/// The rest of the history surface, over the listing the caller above built:
/// one entry by id, a miss, the POST form the browser UI uses, the refusal
/// when no origin is claimed, and `limit`.
async fn history_is_addressable(client: &reqwest::Client, base: &str, rows: &[Value]) {
    // Each is fetchable on its own, by the id the listing gave.
    let id = rows[1]["id"].as_u64().unwrap();
    let one: Value = client
        .get(format!("{base}/cypher/history/{id}"))
        .header("origin", base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(one, rows[1]);

    // An id that was never issued is absent, not an empty answer.
    let missing = client
        .get(format!("{base}/cypher/history/99999"))
        .header("origin", base)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

    // The browser UI asks by POST, because this server sends
    // `Referrer-Policy: no-referrer` and a same-origin GET therefore carries
    // neither `Origin` nor `Referer` — no proof of where it came from, and so
    // no way to be recognized as the local UI. Same path, same answer.
    let posted: Value = client
        .post(format!("{base}/cypher/history"))
        .header("origin", base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(posted, Value::Array(rows.to_vec()));

    // No claim of an origin is a refusal, not a pass.
    let anonymous = client
        .get(format!("{base}/cypher/history"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED);

    // And a caller can ask for just the top of it.
    let recent: Value = client
        .get(format!("{base}/cypher/history?limit=1"))
        .header("origin", base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recent.as_array().unwrap().len(), 1);
}

/// With no token, the only credential left is the same-origin browser check,
/// and that is meaningless once the port faces a network: anyone who can
/// reach it can also load the page. So a tokenless `serve` refuses a
/// non-loopback bind up front, naming what to set.
#[test]
fn a_tokenless_server_refuses_to_bind_off_loopback() {
    let db = Database::in_memory().unwrap();
    let opts = dr_strange_web::ServeOptions {
        addr: "0.0.0.0:0".parse().unwrap(),
        ..Default::default()
    };
    let err = dr_strange_web::serve(db, None, opts)
        .err()
        .expect("must not start")
        .to_string();
    assert!(err.contains("DRSG_TOKEN"), "{err}");
    assert!(err.contains("--addr"), "{err}");
}

/// `/export` and `/snapshot` stream: a chunked body that a reader can consume
/// as it arrives, not a file built in memory first. What the wire carries
/// must still be exactly what it was — JSONL `drsg import` reads, and a
/// snapshot `Database::restore` accepts — and a bad plane name is still a
/// 400, decided before the status line goes out.
#[tokio::test]
async fn export_and_snapshot_stream_the_same_bytes_as_before() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    let resp = client
        .post(format!("{base}/export?plane=startup"))
        .header("origin", &base)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "application/x-ndjson");
    assert_eq!(
        resp.headers()["transfer-encoding"],
        "chunked",
        "the export is streamed, not sized up front"
    );
    let jsonl = resp.text().await.unwrap();
    let lines: Vec<Value> = jsonl
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{jsonl}");
    assert_eq!(lines[0]["external_key"], "alice");

    let missing = client
        .post(format!("{base}/export?plane=nope"))
        .header("origin", &base)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 400);
    assert!(missing.text().await.unwrap().contains("nope"));

    let snap = client
        .get(format!("{base}/snapshot"))
        .header("origin", &base)
        .send()
        .await
        .unwrap();
    assert_eq!(snap.status(), 200);
    assert_eq!(snap.headers()["transfer-encoding"], "chunked");
    let bytes = snap.bytes().await.unwrap();
    let restored = Database::in_memory().unwrap();
    let stats = restored.restore(std::io::Cursor::new(bytes)).unwrap();
    assert_eq!(stats.nodes, 1);
    let plane = restored.plane("startup").unwrap();
    let nodes = plane.query().scan_all().nodes().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].external_key.as_deref(), Some("alice"));
}

/// `POST /ops/deploys` takes the export raw, as a deploy job's `curl
/// --data-binary` sends it, and answers what `ops.deploys` answers.
#[tokio::test]
async fn ops_deploys_takes_a_raw_export_and_answers_the_import() {
    const ROLLOUT: &str = r#"{"kind": "List", "items": [{"kind": "ReplicaSet",
        "metadata": {"name": "api-a", "namespace": "shop",
          "annotations": {"deployment.kubernetes.io/revision": "1"},
          "labels": {"pod-template-hash": "a"},
          "ownerReferences": [{"kind": "Deployment", "name": "api", "controller": true}]},
        "spec": {"replicas": 1, "template": {"spec": {"containers": [{"image": "ghcr.io/acme/api:sha-1a1b1c1"}]}}},
        "status": {"readyReplicas": 1}}]}"#;
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let post = |query: &str| {
        client
            .post(format!("{base}/ops/deploys?{query}"))
            .header("origin", &base)
            .body(ROLLOUT)
            .send()
    };

    let dry = post("plane=startup&format=k8s&environment=prod")
        .await
        .unwrap();
    assert!(dry.status().is_success());
    let dry: Value = dry.json().await.unwrap();
    assert_eq!(dry["read"]["events"], 1, "{dry}");
    assert!(dry["written"].is_null(), "{dry}");

    let q = "plane=startup&format=k8s&environment=prod&apply=true";
    let wrote: Value = post(q).await.unwrap().json().await.unwrap();
    assert_eq!(wrote["plane"], "startup_ops", "{wrote}");
    assert_eq!(wrote["written"]["nodes"], 2, "{wrote}");
    let again: Value = post(q).await.unwrap().json().await.unwrap();
    assert_eq!(again["written"]["nodes"], 0, "{again}");

    // What the import refuses is a 400 with its reason; so is a misspelt parameter.
    let refused = post("plane=startup&format=k8s").await.unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(
        refused
            .text()
            .await
            .unwrap()
            .contains("give the environment")
    );
    let typo = post("plane=startup&format=k8s&enviroment=prod")
        .await
        .unwrap();
    assert_eq!(typo.status(), reqwest::StatusCode::BAD_REQUEST);

    // A code plane the database lacks is the store's answer, not the server's fault.
    let ghost = post("plane=ghost&format=k8s&environment=prod&apply=true")
        .await
        .unwrap();
    assert_eq!(ghost.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    // No origin and no token is refused before anything is read.
    let anon = client
        .post(format!("{base}/ops/deploys?{q}"))
        .body(ROLLOUT)
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), reqwest::StatusCode::UNAUTHORIZED);
}
