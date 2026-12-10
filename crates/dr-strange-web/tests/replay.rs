//! The replay routes end to end: a real `drsg serve` relaying to a stub
//! provider on loopback, which counts what reaches it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use dr_strange_core::{Database, Dir, PropValue};
use dr_strange_replay::config::Config;
use dr_strange_web::replay::ReplayOptions;
use serde_json::{Value, json};

/// One request the stub provider received.
#[derive(Debug, Clone)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// A provider that answers every request with `answer` and keeps what it saw.
fn stub(answer: Value) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut headers = Vec::new();
            let mut length = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                let (name, value) = h.split_once(':').unwrap();
                let name = name.to_ascii_lowercase();
                if name == "content-length" {
                    length = value.trim().parse().unwrap();
                }
                headers.push((name, value.trim().to_string()));
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            log.lock().unwrap().push(Seen {
                line: line.trim_end().to_string(),
                headers,
            });
            let text = answer.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-request-id: up-1\r\nset-cookie: s=1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            )
            .unwrap();
        }
    });
    (format!("http://{addr}"), seen)
}

fn free_addr() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// A server whose OpenAI and Anthropic upstreams are `upstream`; its database
/// is handed back once it starts.
fn serve(upstream: &str) -> (String, Arc<Database>) {
    let addr = free_addr();
    let mut config = Config::default();
    config.upstream.openai = upstream.to_string();
    config.upstream.anthropic = upstream.to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let opts = dr_strange_web::ServeOptions {
            addr,
            replay: ReplayOptions {
                config,
                ..ReplayOptions::default()
            },
            on_start: Some(Box::new(move |db| {
                tx.send(db).unwrap();
            })),
            ..Default::default()
        };
        dr_strange_web::serve(Database::in_memory().unwrap(), None, opts).unwrap();
    });
    let db = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    (format!("http://{addr}"), db)
}

async fn wait_ready(client: &reqwest::Client, base: &str) {
    for _ in 0..80 {
        if client.get(format!("{base}/health")).send().await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server never started listening");
}

fn chat(question: &str) -> Value {
    json!({"model": "m", "messages": [{"role": "user", "content": question}]})
}

async fn post(client: &reqwest::Client, url: &str, body: &Value) -> reqwest::Response {
    client
        .post(url)
        .header("authorization", "Bearer sk-test-key")
        .header("x-private", "not for the provider")
        .json(body)
        .send()
        .await
        .unwrap()
}

fn header(r: &reqwest::Response, name: &str) -> Option<String> {
    r.headers()
        .get(name)
        .map(|v| v.to_str().unwrap().to_string())
}

/// Every string the runs plane holds, on its nodes and their outgoing edges.
fn plane_text(db: &Database) -> String {
    let plane = db.plane("demo_runs").unwrap();
    let mut out = String::new();
    for label in ["Task", "Env", "Msg", "Run"] {
        for node in plane.query().scan_label(label).nodes().unwrap() {
            for prop in node.properties.values() {
                if let PropValue::Str(s) = &prop.value {
                    out.push_str(s);
                }
            }
            for n in plane.neighbors(node.id, Dir::Out, None).unwrap() {
                for prop in plane.edge(n.edge).unwrap().unwrap().properties.values() {
                    if let PropValue::Str(s) = &prop.value {
                        out.push_str(s);
                    }
                }
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_is_recorded_then_replayed_without_reaching_the_provider() {
    let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
        "message": {"role": "assistant", "content": "four"}}],
        "usage": {"prompt_tokens": 9, "completion_tokens": 1}});
    let (upstream, seen) = stub(answer.clone());
    let (base, db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");

    let first = post(&client, &url("replay"), &chat("2+2?")).await;
    assert_eq!(first.status(), 200);
    assert_eq!(header(&first, "x-drsg-served").as_deref(), Some("live"));
    assert_eq!(header(&first, "x-request-id").as_deref(), Some("up-1"));
    assert_eq!(
        header(&first, "set-cookie"),
        None,
        "only named headers come back"
    );
    let run = header(&first, "x-drsg-run").unwrap();
    assert!(run.starts_with("auto-"), "{run}");
    assert_eq!(first.json::<Value>().await.unwrap(), answer);
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].line, "POST /v1/chat/completions HTTP/1.1");
        assert_eq!(seen[0].header("authorization"), Some("Bearer sk-test-key"));
        assert_eq!(
            seen[0].header("x-private"),
            None,
            "only named headers go up"
        );
    }

    let again = post(&client, &url("replay"), &chat("2+2?")).await;
    assert_eq!(again.status(), 200);
    assert_eq!(header(&again, "x-drsg-served").as_deref(), Some("replay"));
    let replayed = header(&again, "x-drsg-run").unwrap();
    assert_ne!(replayed, run, "the same question again is a run of its own");
    assert_eq!(again.json::<Value>().await.unwrap(), answer);
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "a replay never reaches the provider"
    );

    let refused = post(&client, &url("strict"), &chat("3+3?")).await;
    assert_eq!(refused.status(), 422);
    let why = refused.json::<Value>().await.unwrap();
    let message = why["error"]["message"].as_str().unwrap();
    assert!(message.contains("no recorded answer"), "{message}");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "a strict miss never reaches it either"
    );

    let recorded = post(&client, &url("record"), &chat("2+2?")).await;
    assert_eq!(header(&recorded, "x-drsg-served").as_deref(), Some("live"));
    assert_eq!(
        seen.lock().unwrap().len(),
        2,
        "record always asks the model"
    );

    assert!(
        !plane_text(&db).contains("sk-test-key"),
        "a key is never recorded"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declared_name_labels_the_runs_that_follow_until_it_is_cleared() {
    let (upstream, _) = stub(
        json!({"id": "msg_1", "type": "message", "role": "assistant",
        "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn"}),
    );
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = format!("{base}/replay/demo/record/anthropic/v1/messages");
    let body = |q: &str| json!({"model": "m", "max_tokens": 5, "messages": [{"role": "user", "content": q}]});

    let declared = client
        .post(format!("{base}/replay/demo/run/exp-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(declared.json::<Value>().await.unwrap()["run"], "exp-1");
    let named = post(&client, &url, &body("a")).await;
    assert_eq!(header(&named, "x-drsg-run").as_deref(), Some("exp-1"));
    let next = post(&client, &url, &body("b")).await;
    assert_eq!(header(&next, "x-drsg-run").as_deref(), Some("exp-1~2"));

    client
        .post(format!("{base}/replay/demo/run"))
        .send()
        .await
        .unwrap();
    let inferred = post(&client, &url, &body("c")).await;
    assert!(
        header(&inferred, "x-drsg-run")
            .unwrap()
            .starts_with("auto-")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_page_a_foreign_host_and_an_unknown_policy_are_refused() {
    let (upstream, seen) = stub(json!({}));
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = format!("{base}/replay/demo/replay/openai/v1/chat/completions");

    let page = client
        .post(&url)
        .header("origin", "http://evil.example")
        .json(&chat("q"))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 403);
    let rebound = client
        .post(&url)
        .header("host", "evil.example")
        .json(&chat("q"))
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), 403);
    let declare = client
        .post(format!("{base}/replay/demo/run/x"))
        .header("origin", "http://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(declare.status(), 403);
    let policy = client
        .post(format!(
            "{base}/replay/demo/later/openai/v1/chat/completions"
        ))
        .json(&chat("q"))
        .send()
        .await
        .unwrap();
    assert_eq!(policy.status(), 404);
    let format = client
        .post(format!("{base}/replay/demo/replay/cohere/v1/chat"))
        .json(&chat("q"))
        .send()
        .await
        .unwrap();
    assert_eq!(format.status(), 404);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_no_format_reads_is_relayed_and_not_recorded() {
    let (upstream, seen) = stub(json!({"data": []}));
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let models = client
        .get(format!(
            "{base}/replay/demo/replay/openai/v1/models?limit=2"
        ))
        .header("authorization", "Bearer sk-test-key")
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), 200);
    assert_eq!(header(&models, "x-drsg-served"), None);
    assert_eq!(
        seen.lock().unwrap()[0].line,
        "GET /v1/models?limit=2 HTTP/1.1"
    );
}
