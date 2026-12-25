//! Brute-force protection on the bearer check (arch/08 §4.1): a peer that
//! keeps presenting wrong tokens is made to wait, answered 429 before any
//! handler runs, and a correct token clears it. Its own test binary because
//! `DRSG_TOKEN` is process-wide (see `mcp.rs` for why it is set once) and
//! `http.rs` needs it unset — and because the lockout is per peer, and every
//! test in one binary is the same peer.

use std::net::SocketAddr;
use std::time::Duration;

use dr_strange_core::Database;
use serde_json::{Value, json};

const TOKEN: &str = "test-throttle-token";

fn set_token_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: serialised by `Once`, and no server thread — the only reader —
    // exists until this returns (same reasoning as `mcp.rs`).
    ONCE.call_once(|| unsafe { std::env::set_var("DRSG_TOKEN", TOKEN) });
}

fn spawn_server() -> SocketAddr {
    set_token_once();
    let db = Database::in_memory().unwrap();
    serve_on_any_port(
        db,
        dr_strange_web::ServeOptions {
            ..Default::default()
        },
    )
}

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

async fn wait_ready(client: &reqwest::Client, base: &str) {
    for _ in 0..80 {
        if client.get(base).send().await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server never started listening");
}

async fn stats_as(client: &reqwest::Client, base: &str, bearer: &str) -> reqwest::Response {
    client
        .post(format!("{base}/rpc"))
        .header("authorization", format!("Bearer {bearer}"))
        .json(&json!({ "jsonrpc": "2.0", "method": "db.stats", "id": 1 }))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn repeated_wrong_tokens_lock_the_peer_out_and_the_right_one_clears_it() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;

    // The free allowance: each wrong token is an ordinary unauthorized reply.
    for i in 0..dr_strange_web::FREE_FAILURES {
        let resp = stats_as(&client, &base, "nope").await;
        assert_eq!(resp.status(), 200, "attempt {i}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], -32001, "attempt {i}: {body}");
    }

    // One more and the peer is throttled: 429 with a Retry-After.
    let resp = stats_as(&client, &base, "nope").await;
    assert_eq!(resp.status(), 429);
    let retry: u64 = resp.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(retry, 1);

    // While locked out, even the right token is refused — the peer waits —
    // and so is a request to a different route.
    assert_eq!(stats_as(&client, &base, TOKEN).await.status(), 429);
    let history = client
        .get(format!("{base}/cypher/history"))
        .header("authorization", format!("Bearer {TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(history.status(), 429);

    // After the wait, the correct token is accepted and clears the strikes:
    // the free allowance starts over.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let resp = stats_as(&client, &base, TOKEN).await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(body.get("result").is_some(), "{body}");
    for _ in 0..dr_strange_web::FREE_FAILURES {
        assert_eq!(stats_as(&client, &base, "nope").await.status(), 200);
    }

    // A request with no bearer is not a guess: it is neither counted nor
    // blocked, so the liveness probe and the page itself still answer while
    // this client is locked — behind a proxy or NAT many humans share one
    // address, and one guesser must not take the page away from the rest.
    let resp = stats_as(&client, &base, "nope").await;
    assert_eq!(resp.status(), 429);
    let health = client.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(health.status(), 200);
    let page = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(page.status(), 200);
    // The lockout still stands for anything presenting a bearer.
    assert_eq!(stats_as(&client, &base, TOKEN).await.status(), 429);
}

/// Behind a reverse proxy on this machine every client is the same loopback
/// peer; the proxy's `X-Forwarded-For` tells them apart, so a guesser locks
/// out only itself and the next client's guesses and correct token go
/// through as if the guesser had never been.
#[tokio::test]
async fn a_forwarded_client_is_throttled_apart_from_the_others_behind_the_proxy() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let as_client = |ip: &'static str, bearer: &'static str| {
        client
            .post(format!("{base}/rpc"))
            .header("authorization", format!("Bearer {bearer}"))
            .header("x-forwarded-for", ip)
            .json(&json!({ "jsonrpc": "2.0", "method": "db.stats", "id": 1 }))
            .send()
    };
    for _ in 0..dr_strange_web::FREE_FAILURES {
        assert_eq!(
            as_client("203.0.113.9", "nope").await.unwrap().status(),
            200
        );
    }
    assert_eq!(
        as_client("203.0.113.9", "nope").await.unwrap().status(),
        429
    );
    assert_eq!(as_client("203.0.113.9", TOKEN).await.unwrap().status(), 429);
    // Another client through the same proxy is untouched.
    assert_eq!(
        as_client("198.51.100.7", "nope").await.unwrap().status(),
        200
    );
    assert_eq!(
        as_client("198.51.100.7", TOKEN).await.unwrap().status(),
        200
    );
    // And so is a request the proxy did not forward — the peer itself.
    assert_eq!(stats_as(&client, &base, TOKEN).await.status(), 200);
}

/// A proxy may append its own `X-Forwarded-For` line after the client's
/// rather than extend it, so a guesser that forges a new line each time is
/// still counted as the address the proxy saw.
#[tokio::test]
async fn a_forged_forwarded_line_does_not_buy_a_fresh_allowance() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let mut last = 0;
    for i in 0..=dr_strange_web::FREE_FAILURES {
        last = client
            .post(format!("{base}/rpc"))
            .header("authorization", "Bearer nope")
            .header("x-forwarded-for", format!("10.0.0.{i}"))
            .header("x-forwarded-for", "203.0.113.9")
            .json(&json!({ "jsonrpc": "2.0", "method": "db.stats", "id": 1 }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16();
    }
    assert_eq!(last, 429);
}

/// One IPv6 client holds a whole /64, so its addresses are counted as one:
/// a new one with each guess earns no new allowance, and a neighbour network
/// is untouched.
#[tokio::test]
async fn an_ipv6_client_is_counted_by_its_network() {
    let addr = spawn_server();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let guess = |from: String| {
        client
            .post(format!("{base}/rpc"))
            .header("authorization", "Bearer nope")
            .header("x-forwarded-for", from)
            .json(&json!({ "jsonrpc": "2.0", "method": "db.stats", "id": 1 }))
            .send()
    };
    let mut last = 0;
    for i in 0..=dr_strange_web::FREE_FAILURES {
        let resp = guess(format!("2001:db8:0:1:{i}::7")).await.unwrap();
        last = resp.status().as_u16();
    }
    assert_eq!(last, 429);
    let neighbour = guess("2001:db8:0:2::7".into()).await.unwrap();
    assert_eq!(neighbour.status(), 200);
}
