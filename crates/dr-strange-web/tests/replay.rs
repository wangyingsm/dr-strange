//! The replay routes end to end: a real `drsg serve` relaying to a stub
//! provider on loopback, which counts what reaches it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use dr_strange_core::{Database, Dir, PropValue};
use dr_strange_replay::config::{Config, ReplayedUsage, TimeoutSecs};
use dr_strange_web::replay::ReplayOptions;
use serde_json::{Value, json};

/// One request the stub provider received.
#[derive(Debug, Clone)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    body: Value,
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
    stub_raw("application/json", answer.to_string())
}

/// A provider that answers every request with `body` as `content_type`.
fn stub_raw(content_type: &'static str, body: String) -> (String, Arc<Mutex<Vec<Seen>>>) {
    stub_by(move |_| (content_type, body.clone()))
}

/// A server that answers each request with what `respond` makes of its body.
fn stub_by(
    respond: impl Fn(&Value) -> (&'static str, String) + Send + 'static,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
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
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            let request = serde_json::from_slice(&request).unwrap_or(Value::Null);
            let (content_type, body) = respond(&request);
            log.lock().unwrap().push(Seen {
                line: line.trim_end().to_string(),
                headers,
                body: request,
            });
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\nx-request-id: up-1\r\nset-cookie: s=1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (format!("http://{addr}"), seen)
}

/// A server whose OpenAI and Anthropic upstreams are `upstream`; its database
/// is handed back once it starts.
fn serve(upstream: &str) -> (String, Arc<Database>) {
    serve_tree(upstream, None)
}

/// [`serve`], given `root` as the source tree it may stamp runs from.
fn serve_tree(upstream: &str, root: Option<std::path::PathBuf>) -> (String, Arc<Database>) {
    serve_config(upstream, root, Config::default())
}

/// [`serve_tree`], with `config` as the rest of the `[replay]` section.
fn serve_config(
    upstream: &str,
    root: Option<std::path::PathBuf>,
    mut config: Config,
) -> (String, Arc<Database>) {
    config.upstream.openai = upstream.to_string();
    config.upstream.anthropic = upstream.to_string();
    config.upstream.gemini = upstream.to_string();
    let (tx, rx) = mpsc::channel();
    let (bound_tx, bound_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let opts = dr_strange_web::ServeOptions {
            addr: "127.0.0.1:0".parse().unwrap(),
            on_bound: Some(Box::new(move |addr| {
                bound_tx.send(addr).unwrap();
            })),
            source_root: root,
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
    let addr: SocketAddr = bound_rx.recv_timeout(Duration::from_secs(10)).unwrap();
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
    assert_eq!(header(&first, "x-drsg-replayed-from"), None);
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
    assert_eq!(header(&again, "x-drsg-replayed-from"), Some(run.clone()));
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

fn code_props(pairs: &[(&str, &str)]) -> dr_strange_core::Properties {
    let mut props = dr_strange_core::Properties::new();
    for (k, v) in pairs {
        props.insert(
            (*k).into(),
            dr_strange_core::PropDesc::new(PropValue::Str((*v).into())),
        );
    }
    props
}

fn the_run(db: &Database) -> dr_strange_core::NodeRecord {
    let mut runs = db
        .plane("demo_runs")
        .unwrap()
        .query()
        .scan_label("Run")
        .nodes()
        .unwrap();
    assert_eq!(runs.len(), 1);
    runs.remove(0)
}

fn prop(run: &dr_strange_core::NodeRecord, key: &str) -> Option<String> {
    match run.properties.get(key).map(|p| &p.value) {
        Some(PropValue::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_run_without_a_tree_keeps_the_commit_it_began_on_as_its_base() {
    let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
        "message": {"role": "assistant", "content": "four"}}]});
    let (upstream, _seen) = stub(answer);
    let (base, db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let code = db
        .create_plane("demo", code_props(&[("synced_commit", "aaaa")]))
        .unwrap();
    let url = format!("{base}/replay/demo/record/openai/v1/chat/completions");
    post(&client, &url, &chat("2+2?")).await;
    code.set_properties(code_props(&[("synced_commit", "bbbb")]))
        .unwrap();
    let mut next = chat("2+2?");
    next["messages"].as_array_mut().unwrap().extend([
        json!({"role": "assistant", "content": "four"}),
        json!({"role": "user", "content": "sure?"}),
    ]);
    post(&client, &url, &next).await;
    let run = the_run(&db);
    assert_eq!(
        prop(&run, "base").as_deref(),
        Some("aaaa"),
        "the commit it began on"
    );
    assert_eq!(
        prop(&run, "rev"),
        None,
        "unread, the tree may have been dirty"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_run_on_uncommitted_code_has_a_base_and_a_tree_but_no_rev() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q"]);
    std::fs::write(repo.path().join("agent.py"), "v1\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "v1"]);
    std::fs::write(repo.path().join("agent.py"), "v2\n").unwrap();
    let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
        "message": {"role": "assistant", "content": "four"}}]});
    let (upstream, _seen) = stub(answer);
    let (base, db) = serve_tree(&upstream, Some(repo.path().to_path_buf()));
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let root = repo.path().to_str().unwrap();
    db.create_plane(
        "demo",
        code_props(&[("synced_root", root), ("synced_commit", "stale")]),
    )
    .unwrap();
    let url = format!("{base}/replay/demo/record/openai/v1/chat/completions");
    post(&client, &url, &chat("2+2?")).await;
    let run = the_run(&db);
    assert_eq!(
        prop(&run, "base"),
        Some(git(&["rev-parse", "HEAD"])),
        "read from git, not the plane"
    );
    assert_eq!(prop(&run, "rev"), None);
    git(&["commit", "-q", "-am", "v2"]);
    assert_eq!(
        prop(&run, "tree"),
        Some(git(&["rev-parse", "HEAD^{tree}"])),
        "the tree its commit has"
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
async fn concurrent_first_calls_under_one_declared_name_each_start_their_own_run() {
    const N: usize = 8;
    let (upstream, _) = echo();
    let (base, db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    client
        .post(format!("{base}/replay/demo/run/batch"))
        .send()
        .await
        .unwrap();
    let url = format!("{base}/replay/demo/record/openai/v1/chat/completions");
    let calls = (0..N).map(|i| {
        let (client, url) = (&client, &url);
        async move { post(client, url, &chat(&format!("task {i}"))).await }
    });
    let answered = futures_util::future::join_all(calls).await;
    let names: ahash::AHashSet<String> = answered
        .iter()
        .map(|r| header(r, "x-drsg-run").unwrap())
        .collect();
    assert_eq!(names.len(), N, "every call took its own run: {names:?}");

    let handle = db.plane("demo_runs").unwrap();
    let runs = handle.query().scan_label("Run").nodes().unwrap();
    assert_eq!(runs.len(), N);
    for r in &runs {
        assert_eq!(
            r.properties.get("calls").map(|p| &p.value),
            Some(&PropValue::Int(1))
        );
        let ends = handle.neighbors(r.id, Dir::Out, Some("ENDS")).unwrap();
        assert_eq!(ends.len(), 1, "{:?}", r.external_key);
    }
}

/// A provider that answers each chat question with `<question>!`.
fn echo() -> (String, Arc<Mutex<Vec<Seen>>>) {
    stub_by(|body| {
        let asked = body["messages"][0]["content"].as_str().unwrap_or_default();
        let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": format!("{asked}!")}}]});
        ("application/json", answer.to_string())
    })
}

async fn said(r: reqwest::Response) -> String {
    let body = r.json::<Value>().await.unwrap();
    body["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prefix_pin_serves_every_run_one_declared_name_recorded_and_refuses_the_rest() {
    let (upstream, seen) = echo();
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");
    let declare = |name: &str| client.post(format!("{base}/replay/demo/run/{name}")).send();

    declare("base").await.unwrap();
    for part in ["p1", "p2", "p3"] {
        post(&client, &url("record"), &chat(part)).await;
    }
    declare("other").await.unwrap();
    post(&client, &url("record"), &chat("p1")).await;
    client
        .post(format!("{base}/replay/demo/run"))
        .send()
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 4);

    for (part, run) in [("p1", "base"), ("p2", "base~2"), ("p3", "base~3")] {
        let served = post(&client, &url("pin-prefix:base"), &chat(part)).await;
        assert_eq!(header(&served, "x-drsg-served").as_deref(), Some("replay"));
        assert_eq!(
            header(&served, "x-drsg-replayed-from").as_deref(),
            Some(run)
        );
        assert_eq!(said(served).await, format!("{part}!"));
    }
    let own = post(&client, &url("pin:base~2"), &chat("p2")).await;
    assert_eq!(
        header(&own, "x-drsg-replayed-from").as_deref(),
        Some("base~2")
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        4,
        "no pinned call reached the provider"
    );

    for (policy, part) in [
        ("pin-prefix:base", "p4"),
        ("pin:base~2", "p1"),
        ("pin-prefix:zz", "p1"),
    ] {
        let refused = post(&client, &url(policy), &chat(part)).await;
        assert_eq!(refused.status(), 422, "{policy} {part}");
        let why = refused.text().await.unwrap();
        assert!(why.contains("no recorded answer"), "{policy}: {why}");
    }
    assert_eq!(
        seen.lock().unwrap().len(),
        4,
        "a pinned miss is not asked live"
    );

    let empty = post(&client, &url("pin-prefix:"), &chat("p1")).await;
    assert_eq!(empty.status(), 404);
    assert!(empty.text().await.unwrap().contains("pin-prefix:<name>"));
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_asking_the_same_under_a_prefix_pin_are_served_each_recording_once() {
    let answered = std::sync::atomic::AtomicUsize::new(0);
    let (upstream, seen) = stub_by(move |_| {
        let n = answered.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": format!("take {n}")}}]});
        ("application/json", answer.to_string())
    });
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");
    let declare = |name: &str| client.post(format!("{base}/replay/demo/run/{name}")).send();

    declare("group").await.unwrap();
    for _ in 0..2 {
        post(&client, &url("record"), &chat("same task")).await;
    }
    declare("again").await.unwrap();
    let mut served = Vec::new();
    for _ in 0..2 {
        let r = post(&client, &url("pin-prefix:group"), &chat("same task")).await;
        served.push(header(&r, "x-drsg-replayed-from").unwrap());
    }
    served.sort();
    assert_eq!(served, ["group", "group~2"], "each recording once");
    assert_eq!(seen.lock().unwrap().len(), 2, "none asked live");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_is_served_only_answers_recorded_for_the_model_it_names() {
    let (upstream, seen) = stub_by(|body| {
        let model = body["model"].as_str().unwrap_or_default();
        let answer = json!({"id": "chatcmpl-1", "model": format!("{model}-dated"),
            "choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": format!("{model} says")}}]});
        ("application/json", answer.to_string())
    });
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");
    let asking =
        |model: &str| json!({"model": model, "messages": [{"role": "user", "content": "q"}]});

    for model in ["A", "A", "B"] {
        post(&client, &url("record"), &asking(model)).await;
    }
    let b = post(&client, &url("replay"), &asking("B")).await;
    assert_eq!(header(&b, "x-drsg-served").as_deref(), Some("replay"));
    assert_eq!(
        header(&b, "x-drsg-model").as_deref(),
        Some("B-dated"),
        "the model that answered, as its response reported it"
    );
    assert_eq!(said(b).await, "B says", "not the answer most runs gave");
    let refused = post(&client, &url("strict"), &asking("C")).await;
    assert_eq!(refused.status(), 422);
    let why = refused.text().await.unwrap();
    assert!(why.contains("no run asking for `C`"), "{why}");
    assert_eq!(
        seen.lock().unwrap().len(),
        3,
        "neither reached the provider"
    );
    let live = post(&client, &url("replay"), &asking("C")).await;
    assert_eq!(header(&live, "x-drsg-served").as_deref(), Some("live"));
    assert_eq!(
        header(&live, "x-drsg-model"),
        None,
        "a live answer is its own"
    );
    assert_eq!(said(live).await, "C says");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_is_served_only_answers_recorded_under_its_own_thinking_switch() {
    let (upstream, seen) = stub_by(|body| {
        let thinking = body["thinking"]["type"].as_str().unwrap_or("default");
        let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": format!("thinking {thinking}")}}]});
        ("application/json", answer.to_string())
    });
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");
    let thinking = |t: &str| {
        json!({"model": "m", "messages": [{"role": "user", "content": "q"}],
            "thinking": {"type": t}, "temperature": 0})
    };

    post(&client, &url("record"), &thinking("enabled")).await;
    post(&client, &url("record"), &thinking("disabled")).await;
    let off = post(&client, &url("strict"), &thinking("disabled")).await;
    assert_eq!(
        header(&off, "x-drsg-params").as_deref(),
        Some(r#"{"thinking":{"type":"disabled"}}"#),
        "the matched parameters it was recorded under"
    );
    assert_eq!(said(off).await, "thinking disabled");
    let mut on = thinking("enabled");
    on["temperature"] = json!(1);
    let on = post(&client, &url("strict"), &on).await;
    assert_eq!(
        said(on).await,
        "thinking enabled",
        "temperature is not matched on"
    );
    let refused = post(&client, &url("strict"), &chat("q")).await;
    assert_eq!(refused.status(), 422);
    let why = refused.text().await.unwrap();
    assert!(why.contains("no run asking with `{}`"), "{why}");
    assert_eq!(seen.lock().unwrap().len(), 2, "none reached the provider");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replayed_answer_is_recorded_as_a_copy_and_never_served_or_counted() {
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let (upstream, seen) = stub_by(move |_| {
        let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let word = if n == 2 { "no" } else { "yes" };
        let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": word}}]});
        ("application/json", answer.to_string())
    });
    let (base, db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");

    let mut live = Vec::new();
    for _ in 0..3 {
        let r = post(&client, &url("record"), &chat("q")).await;
        live.push(header(&r, "x-drsg-run").unwrap());
    }
    let mut copy = String::new();
    for _ in 0..3 {
        let r = post(&client, &url("replay"), &chat("q")).await;
        assert_eq!(header(&r, "x-drsg-served").as_deref(), Some("replay"));
        let from = header(&r, "x-drsg-replayed-from").unwrap();
        assert!(
            live[..2].contains(&from),
            "served from a live run, not a copy: {from}"
        );
        copy = header(&r, "x-drsg-run").unwrap();
        assert!(
            !live.contains(&copy),
            "a replay is recorded as a run of its own"
        );
        assert_eq!(
            said(r).await,
            "yes",
            "copies of `yes` do not outvote anything"
        );
    }
    let pinned = post(&client, &url(&format!("pin:{copy}")), &chat("q")).await;
    assert_eq!(pinned.status(), 422);
    let why = pinned.text().await.unwrap();
    assert!(why.contains("only as a replayed copy"), "{why}");
    assert_eq!(
        seen.lock().unwrap().len(),
        3,
        "only the recordings reached the provider"
    );
    let plane = db.plane("demo_runs").unwrap();
    let mut from = Vec::new();
    for node in plane.query().scan_label("Msg").nodes().unwrap() {
        for n in plane.neighbors(node.id, Dir::In, None).unwrap() {
            let edge = plane.edge(n.edge).unwrap().unwrap();
            if let Some(PropValue::Str(run)) =
                edge.properties.get("replayed_from").map(|p| &p.value)
            {
                from.push(run.clone());
            }
        }
    }
    assert_eq!(from.len(), 3, "each copy names the run it was served from");
    assert!(from.iter().all(|f| live[..2].contains(f)), "{from:?}");
    let listed = dr_strange_replay::runs::runs(&plane, &Default::default()).unwrap();
    assert_eq!(
        listed.matches("1 call(s), 1 replayed").count(),
        3,
        "{listed}"
    );
}

/// A proxy on this machine is a loopback peer and may send a loopback `Host`;
/// what it adds to a request is all that shows the caller is elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_a_proxy_forwarded_is_refused() {
    let (upstream, seen) = stub(json!({}));
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    for (name, value) in [
        ("x-forwarded-for", "203.0.113.9"),
        ("x-real-ip", "203.0.113.9"),
        ("forwarded", "for=203.0.113.9"),
        ("via", "1.1 proxy"),
    ] {
        let relayed = client
            .post(format!(
                "{base}/replay/demo/record/openai/v1/chat/completions"
            ))
            .header(name, value)
            .json(&chat("q"))
            .send()
            .await
            .unwrap();
        assert_eq!(relayed.status(), 403, "{name}");
        let declared = client
            .post(format!("{base}/replay/demo/run/x"))
            .header(name, value)
            .send()
            .await
            .unwrap();
        assert_eq!(declared.status(), 403, "{name}");
    }
    assert_eq!(
        seen.lock().unwrap().len(),
        0,
        "nothing reached the provider"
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

/// An Anthropic stream: text in two deltas, then the stop.
fn anthropic_stream() -> String {
    let events = [
        (
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_s", "type": "message",
            "role": "assistant", "model": "m", "content": [], "stop_reason": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "Hello, "}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "world."}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 4}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ];
    events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect()
}

/// Retries `url` until the plane answers it, for a recording that lands just
/// after the stream it records has reached the caller.
async fn once_recorded(client: &reqwest::Client, url: &str, body: &Value) -> reqwest::Response {
    for _ in 0..80 {
        let r = post(client, url, body).await;
        if r.status() == 200 {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the stream was never recorded");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_stream_is_relayed_as_sent_and_replayed_whole_or_streamed() {
    let sent = anthropic_stream();
    let (upstream, seen) = stub_raw("text/event-stream", sent.clone());
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/anthropic/v1/messages");
    let ask = |stream: bool| {
        json!({"model": "m", "max_tokens": 9, "stream": stream,
        "messages": [{"role": "user", "content": "greet"}]})
    };

    let live = post(&client, &url("record"), &ask(true)).await;
    assert_eq!(
        header(&live, "content-type").as_deref(),
        Some("text/event-stream")
    );
    assert_eq!(header(&live, "x-drsg-served").as_deref(), Some("live"));
    assert_eq!(
        live.text().await.unwrap(),
        sent,
        "a live stream reaches the caller untouched"
    );

    let whole = once_recorded(&client, &url("strict"), &ask(false)).await;
    assert_eq!(
        header(&whole, "content-type").as_deref(),
        Some("application/json")
    );
    let body = whole.json::<Value>().await.unwrap();
    assert_eq!(body["content"][0]["text"], "Hello, world.");
    assert_eq!(body["usage"]["output_tokens"], 4);

    let streamed = post(&client, &url("strict"), &ask(true)).await;
    assert_eq!(
        header(&streamed, "content-type").as_deref(),
        Some("text/event-stream")
    );
    let text = streamed.text().await.unwrap();
    assert!(text.starts_with("event: message_start"), "{text}");
    assert!(text.contains("Hello, world."), "{text}");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "both replays came from the plane"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replayed_answer_reports_no_tokens_when_set_to_zero_streamed_or_not() {
    let (upstream, _seen) = stub_raw("text/event-stream", anthropic_stream());
    let config = Config {
        replayed_usage: ReplayedUsage::Zero,
        ..Config::default()
    };
    let (base, _db) = serve_config(&upstream, None, config);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/anthropic/v1/messages");
    let ask = |stream: bool| {
        json!({"model": "m", "max_tokens": 9, "stream": stream,
        "messages": [{"role": "user", "content": "greet"}]})
    };

    let live = post(&client, &url("record"), &ask(true)).await;
    assert!(live.text().await.unwrap().contains(r#""output_tokens":4"#));
    let whole = once_recorded(&client, &url("strict"), &ask(false)).await;
    let body = whole.json::<Value>().await.unwrap();
    assert_eq!(body["content"][0]["text"], "Hello, world.");
    assert_eq!(body["usage"]["output_tokens"], 0);
    assert_eq!(body["usage"]["input_tokens"], 0);
    let streamed = post(&client, &url("strict"), &ask(true)).await;
    let text = streamed.text().await.unwrap();
    assert!(text.contains("Hello, world."), "{text}");
    assert!(text.contains(r#""output_tokens":0"#), "{text}");
    assert!(!text.contains(r#""output_tokens":4"#), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gemini_answer_replays_as_events_or_as_an_array() {
    let (upstream, seen) = stub(
        json!({"responseId": "r1", "modelVersion": "g-1", "candidates": [
        {"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}]}),
    );
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let ask = json!({"contents": [{"role": "user", "parts": [{"text": "hello"}]}]});
    let path = format!("{base}/replay/demo/replay/gemini/v1beta/models/g-1");

    let live = post(
        &client,
        &format!("{path}:generateContent?key=AIza-test"),
        &ask,
    )
    .await;
    assert_eq!(header(&live, "x-drsg-served").as_deref(), Some("live"));
    assert_eq!(
        seen.lock().unwrap()[0].line,
        "POST /v1beta/models/g-1:generateContent?key=AIza-test HTTP/1.1"
    );

    let events = post(
        &client,
        &format!("{path}:streamGenerateContent?alt=sse&key=AIza-test"),
        &ask,
    )
    .await;
    assert_eq!(header(&events, "x-drsg-served").as_deref(), Some("replay"));
    assert_eq!(
        header(&events, "content-type").as_deref(),
        Some("text/event-stream")
    );
    assert!(events.text().await.unwrap().starts_with("data: {"));
    let array = post(&client, &format!("{path}:streamGenerateContent"), &ask).await;
    assert_eq!(
        header(&array, "content-type").as_deref(),
        Some("application/json")
    );
    let chunks = array.json::<Value>().await.unwrap();
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["text"],
        "hi"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_responses_stream_is_recorded_and_replayed_whole_or_streamed() {
    use dr_strange_replay::live::Format;
    let answer = json!({"id": "resp_1", "object": "response", "model": "m",
        "status": "completed", "output": [{"type": "message", "id": "msg_1",
            "role": "assistant", "content": [{"type": "output_text", "text": "Hi."}]}],
        "usage": {"input_tokens": 3, "output_tokens": 2}});
    let sent = dr_strange_replay::sse::playback(Format::Responses, &answer, true);
    let (upstream, seen) = stub_raw("text/event-stream", sent.clone());
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/responses/v1/responses");
    let ask = |stream: bool| json!({"model": "m", "stream": stream, "input": "greet"});

    let live = post(&client, &url("record"), &ask(true)).await;
    assert_eq!(header(&live, "x-drsg-served").as_deref(), Some("live"));
    assert_eq!(live.text().await.unwrap(), sent);
    assert_eq!(seen.lock().unwrap()[0].line, "POST /v1/responses HTTP/1.1");

    let whole = once_recorded(&client, &url("strict"), &ask(false)).await;
    let body = whole.json::<Value>().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "Hi.");
    let streamed = post(&client, &url("strict"), &ask(true)).await;
    let text = streamed.text().await.unwrap();
    assert!(text.starts_with("event: response.created"), "{text}");
    assert!(text.contains("event: response.completed"), "{text}");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "both replays came from the plane"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_responses_thread_is_recorded_whole_and_replayed_under_ids_of_its_own() {
    let answer = json!({"id": "resp_1", "object": "response", "model": "m",
        "status": "completed", "output": [{"type": "message", "id": "msg_1",
            "role": "assistant", "content": [{"type": "output_text", "text": "Hi."}]}],
        "usage": {"input_tokens": 3, "output_tokens": 2}});
    let (upstream, seen) = stub(answer);
    let (base, db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/responses/v1/responses");
    let after =
        |id: &str, text: &str| json!({"model": "m", "previous_response_id": id, "input": text});
    let first = json!({"model": "m", "input": "greet"});

    post(&client, &url("record"), &first).await;
    let next = post(&client, &url("record"), &after("resp_1", "again")).await;
    assert_eq!(header(&next, "x-drsg-served").as_deref(), Some("live"));
    assert_eq!(
        seen.lock().unwrap()[1].body["previous_response_id"],
        "resp_1",
        "a provider's own id is sent on as it came"
    );
    assert_eq!(
        live_runs(&db, "proxy").len(),
        1,
        "the continue joined the run"
    );
    assert_eq!(live_runs(&db, "proxy")[0].1, 2);

    let opened = once_recorded(&client, &url("strict"), &first).await;
    let issued = opened.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(issued.starts_with("resp_drsg"), "{issued}");
    let replayed = post(&client, &url("strict"), &after(&issued, "again")).await;
    assert_eq!(
        replayed.status(),
        200,
        "the continue resolves to the whole call"
    );
    assert_eq!(
        header(&replayed, "x-drsg-served").as_deref(),
        Some("replay")
    );
    let reissued = replayed.json::<Value>().await.unwrap()["id"].clone();
    assert_ne!(reissued, json!(issued));
    assert_eq!(seen.lock().unwrap().len(), 2, "both came from the plane");

    let went_live = post(&client, &url("replay"), &after(&issued, "something new")).await;
    assert_eq!(header(&went_live, "x-drsg-served").as_deref(), Some("live"));
    let sent = seen.lock().unwrap()[2].body.clone();
    assert!(sent.get("previous_response_id").is_none(), "{sent}");
    assert_eq!(sent["input"].as_array().unwrap().len(), 3, "{sent}");

    let unheld = post(&client, &url("strict"), &after("resp_gone", "again")).await;
    assert_eq!(unheld.status(), 422);
    let why = unheld.json::<Value>().await.unwrap();
    assert!(
        why["error"]["message"]
            .as_str()
            .unwrap()
            .contains("does not hold"),
        "{why}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_anthropic_thread_continue_is_replayed_from_the_whole_conversation() {
    let answer = json!({"id": "msg_up", "type": "message", "role": "assistant", "model": "m",
        "content": [{"type": "text", "text": "Hello."}], "stop_reason": "end_turn",
        "usage": {"input_tokens": 3, "output_tokens": 2}});
    let (upstream, seen) = stub(answer);
    let (base, db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = |policy: &str| format!("{base}/replay/demo/{policy}/anthropic/v1/messages");
    let create = json!({"model": "m", "thread": {"type": "create"}, "system": "be brief",
        "max_tokens": 9, "messages": [{"role": "user", "content": "hi"}]});
    let next = |id: &str| {
        json!({"model": "m", "max_tokens": 9,
        "thread": {"type": "continue", "previous_message_id": id},
        "messages": [{"role": "user", "content": "again"}]})
    };

    post(&client, &url("record"), &create).await;
    post(&client, &url("record"), &next("msg_up")).await;
    assert_eq!(live_runs(&db, "proxy")[0].1, 2);

    let opened = once_recorded(&client, &url("strict"), &create).await;
    let issued = opened.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(issued.starts_with("msg_drsg"), "{issued}");
    let replayed = post(&client, &url("strict"), &next(&issued)).await;
    assert_eq!(replayed.status(), 200);
    assert_eq!(
        seen.lock().unwrap().len(),
        2,
        "the replays came from the plane"
    );

    post(&client, &url("record"), &next(&issued)).await;
    let sent = seen.lock().unwrap()[2].body.clone();
    assert_eq!(sent["thread"], json!({"type": "create"}), "{sent}");
    assert_eq!(sent["system"], "be brief");
    assert_eq!(sent["messages"].as_array().unwrap().len(), 3, "{sent}");
}

/// One OTLP/JSON log record of a Claude Code body event.
fn body_event(name: &str, attributes: &[(&str, Value)]) -> Value {
    let attributes: Vec<Value> = std::iter::once(("event.name", json!(name)))
        .chain(attributes.iter().cloned())
        .map(|(key, value)| json!({"key": key, "value": {"stringValue": value.as_str().map_or_else(|| value.to_string(), str::to_string)}}))
        .collect();
    json!({"timeUnixNano": "1765400000000000000", "attributes": attributes})
}

fn logs_export(records: Vec<Value>) -> Value {
    json!({"resourceLogs": [{"resource": {"attributes": [
        {"key": "service.name", "value": {"stringValue": "claude-code"}}]},
        "scopeLogs": [{"scope": {"name": "com.anthropic.claude_code.events"},
            "logRecords": records}]}]})
}

/// The live runs a source recorded, and how many calls each holds.
fn live_runs(db: &Database, source: &str) -> Vec<(String, i64)> {
    let Ok(plane) = db.plane("demo_runs") else {
        return Vec::new();
    };
    plane
        .query()
        .scan_label("Run")
        .nodes()
        .unwrap()
        .into_iter()
        .filter(|r| {
            r.external_key
                .as_deref()
                .is_some_and(|k| k.starts_with(&format!("run:{source}:")))
        })
        .map(|r| {
            let calls = match r.properties.get("calls").map(|p| &p.value) {
                Some(PropValue::Int(n)) => *n,
                _ => 0,
            };
            (r.external_key.unwrap(), calls)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_body_events_become_runs_across_batches_and_encodings() {
    let (base, db) = serve("http://127.0.0.1:9");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = format!("{base}/replay/demo/otlp/v1/logs");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dr-strange-replay/tests/fixtures/claude-code");
    let index = std::fs::read_to_string(dir.join("index.jsonl")).unwrap();
    let file = |name: &Value| std::fs::read_to_string(dir.join(name.as_str().unwrap())).unwrap();
    let mut requests = Vec::new();
    let mut responses = Vec::new();
    for (n, line) in index.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        let entry: Value = serde_json::from_str(line).unwrap();
        let id = json!(format!("body-{n}"));
        requests.push(body_event(
            "api_request_body",
            &[
                ("request_body_id", id.clone()),
                ("body", json!(file(&entry["request_file"]))),
            ],
        ));
        responses.push(body_event(
            "claude_code.api_response_body",
            &[
                ("request_body_id", id),
                ("request_id", entry["request_id"].clone()),
                ("message.id", entry["message_id"].clone()),
                ("body", json!(file(&entry["response_file"]))),
            ],
        ));
    }
    let calls = requests.len();

    let first = client
        .post(&url)
        .json(&logs_export(requests))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    assert_eq!(first.json::<Value>().await.unwrap(), json!({}));
    assert!(
        live_runs(&db, "claude-code").is_empty(),
        "requests alone wait"
    );

    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(logs_export(responses).to_string().as_bytes())
        .unwrap();
    let second = client
        .post(&url)
        .header("content-type", "application/json")
        .header("content-encoding", "gzip")
        .body(gz.finish().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 200);
    assert_eq!(second.json::<Value>().await.unwrap(), json!({}));
    let runs = live_runs(&db, "claude-code");
    assert!(!runs.is_empty());
    assert_eq!(
        runs.iter().map(|(_, n)| *n).sum::<i64>(),
        i64::try_from(calls).unwrap(),
        "every call recorded once: {runs:?}"
    );

    let cut = body_event(
        "api_request_body",
        &[
            ("request_body_id", json!("cut")),
            ("body", json!("{\"thread\":")),
            ("body_truncated", json!("true")),
            ("body_length", json!("90000")),
        ],
    );
    let answer = body_event(
        "api_response_body",
        &[
            ("request_body_id", json!("cut")),
            ("request_id", json!("req_cut")),
            ("body", json!("{}")),
        ],
    );
    let refused = client
        .post(&url)
        .json(&logs_export(vec![cut, answer]))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(refused["partialSuccess"]["rejectedLogRecords"], 1);
    let why = refused["partialSuccess"]["errorMessage"].as_str().unwrap();
    assert!(
        why.contains("req_cut") && why.contains("CLAUDE_CODE_OTEL_CONTENT_MAX_LENGTH"),
        "{why}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_otlp_routes_refuse_what_is_not_an_export() {
    let (base, _db) = serve("http://127.0.0.1:9");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let logs = format!("{base}/replay/demo/otlp/v1/logs");
    let traces = format!("{base}/replay/demo/otlp/v1/traces");
    let plain = client
        .post(&logs)
        .header("content-type", "text/plain")
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), 415);
    let bad = client
        .post(&logs)
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let unzipped = client
        .post(&logs)
        .header("content-type", "application/json")
        .header("content-encoding", "gzip")
        .body("not gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(unzipped.status(), 400);
    let browser = client
        .post(&logs)
        .header("origin", "http://evil.example")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(browser.status(), 403);
    let spans = client
        .post(&traces)
        .header("content-type", "application/x-protobuf")
        .body(Vec::new())
        .send()
        .await
        .unwrap();
    assert_eq!(
        spans.status(),
        200,
        "an empty protobuf export is a valid one"
    );
    assert_eq!(
        spans.headers()["content-type"].to_str().unwrap(),
        "application/x-protobuf"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn codebuddy_span_events_become_a_run_that_is_never_served() {
    let (base, db) = serve("http://127.0.0.1:9");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let ask = json!({"model": "m", "messages": [{"role": "user", "content": "list"}]});
    let record = json!({"id": "resp_1", "request_id": "req_1", "model": "m",
        "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": "a.txt"}]}],
        "usage": {"inputTokens": 4, "outputTokens": 2}});
    let attr = |key: &str, value: String| json!({"key": key, "value": {"stringValue": value}});
    let export = json!({"resourceSpans": [{"scopeSpans": [{"spans": [{
    "traceId": "01010101010101010101010101010101", "spanId": "0202020202020202",
    "name": "codebuddy_code.interaction", "startTimeUnixNano": "1", "endTimeUnixNano": "2",
    "events": [
        {"name": "api_request_body", "timeUnixNano": "1765400000000000000", "attributes": [
            attr("request_body_id", "b1".into()), attr("body", ask.to_string())]},
        {"name": "api_response_body", "timeUnixNano": "1765400001000000000", "attributes": [
            attr("request_body_id", "b1".into()), attr("request_id", "req_1".into()),
            attr("body", record.to_string())]}
    ]}]}]}]});
    let taken = client
        .post(format!("{base}/replay/demo/otlp/v1/traces"))
        .json(&export)
        .send()
        .await
        .unwrap();
    assert_eq!(taken.status(), 200);
    assert_eq!(taken.json::<Value>().await.unwrap(), json!({}));
    assert_eq!(live_runs(&db, "codebuddy").len(), 1);

    let strict = post(
        &client,
        &format!("{base}/replay/demo/strict/openai/v1/chat/completions"),
        &ask,
    )
    .await;
    assert_eq!(
        strict.status(),
        422,
        "a record no client received is not served"
    );
    let why = strict.text().await.unwrap();
    assert!(why.contains("body to serve"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ai_sdk_call_spans_become_a_run_that_is_never_served() {
    let (base, db) = serve("http://127.0.0.1:9");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let prompt = json!([{"role": "user", "content": [{"type": "text", "text": "list"}]}]);
    let attr = |key: &str, value: Value| json!({"key": key, "value": value});
    let s = |v: &str| json!({"stringValue": v});
    let export = json!({"resourceSpans": [{"scopeSpans": [{"spans": [{
    "traceId": "01010101010101010101010101010101", "spanId": "0202020202020202",
    "name": "ai.streamText.doStream",
    "startTimeUnixNano": "1765400000000000000", "endTimeUnixNano": "1765400001000000000",
    "attributes": [
        attr("ai.model.provider", s("openai.chat")),
        attr("ai.model.id", s("m")),
        attr("ai.prompt.messages", s(&prompt.to_string())),
        attr("ai.response.text", s("a.txt")),
        attr("ai.response.finishReason", s("stop")),
        attr("ai.response.id", s("r1")),
        attr("ai.usage.inputTokens", json!({"intValue": "4"})),
    ]}]}]}]});
    let taken = client
        .post(format!("{base}/replay/demo/otlp/v1/traces"))
        .json(&export)
        .send()
        .await
        .unwrap();
    assert_eq!(taken.status(), 200);
    assert_eq!(taken.json::<Value>().await.unwrap(), json!({}));
    assert_eq!(live_runs(&db, "ai-sdk").len(), 1);

    let ask = json!({"model": "m", "messages": [{"role": "user", "content": "list"}]});
    let strict = post(
        &client,
        &format!("{base}/replay/demo/strict/openai/v1/chat/completions"),
        &ask,
    )
    .await;
    assert_eq!(
        strict.status(),
        422,
        "a call kept without a body is not served"
    );
    let why = strict.text().await.unwrap();
    assert!(why.contains("body to serve"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_pi_pushes_is_recorded_whole_and_served_back() {
    let (base, db) = serve("http://127.0.0.1:9");
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let ask = json!({"model": "m", "max_tokens": 8,
        "messages": [{"role": "user", "content": "hi"}]});
    let call = json!({"api": "anthropic-messages", "request": ask, "at": 1_765_400_000_000_i64,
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
            {"type": "message_stop"}]});
    let pushed = post(&client, &format!("{base}/replay/demo/pi/v1/calls"), &call).await;
    assert_eq!(pushed.status(), 200);
    let run = pushed.json::<Value>().await.unwrap()["run"].clone();
    assert!(run.as_str().is_some_and(|r| r.starts_with("pi:")), "{run}");
    assert_eq!(live_runs(&db, "pi").len(), 1);

    let strict = post(
        &client,
        &format!("{base}/replay/demo/strict/anthropic/v1/messages"),
        &ask,
    )
    .await;
    assert_eq!(strict.status(), 200);
    let served = strict.json::<Value>().await.unwrap();
    assert_eq!(served["content"][0]["text"], "hello");

    let refused = post(
        &client,
        &format!("{base}/replay/demo/pi/v1/calls"),
        &json!({"api": "bedrock-converse-stream"}),
    )
    .await;
    assert_eq!(refused.status(), 422);
    let why = refused.json::<Value>().await.unwrap();
    assert!(why["error"].as_str().unwrap().contains("bedrock"), "{why}");

    let not_json = client
        .post(format!("{base}/replay/demo/pi/v1/calls"))
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(not_json.status(), 400);
    let unreadable = post(
        &client,
        &format!("{base}/replay/demo/pi/v1/calls"),
        &json!({"api": "anthropic-messages", "request": {"model": "m"},
            "events": call["events"]}),
    )
    .await;
    assert_eq!(unreadable.status(), 422, "a request with no messages");
    let why = unreadable.json::<Value>().await.unwrap();
    assert!(why["error"].as_str().unwrap().contains("messages"), "{why}");
}

/// An answer asking for `read` on `a`.
fn asks_to_read() -> Value {
    json!({"id": "chatcmpl-t", "model": "m", "choices": [{"finish_reason": "tool_calls",
        "message": {"role": "assistant", "content": null, "tool_calls": [{"id": "call_1",
        "type": "function", "function": {"name": "mcp__fs__read", "arguments": "{\"path\":\"a\"}"}}]}}]})
}

async fn tool_op(client: &reqwest::Client, base: &str, op: Value) -> Value {
    post(client, &format!("{base}/replay/demo/tool/fs"), &op)
        .await
        .json()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_result_is_recorded_under_the_answer_then_served_by_a_replay() {
    let (upstream, _seen) = stub(asks_to_read());
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let early = tool_op(
        &client,
        &base,
        json!({"op": "call", "tool": "read", "arguments": {"path": "a"}}),
    )
    .await;
    assert_eq!(early["action"], "forward");
    assert!(early.get("ticket").is_none(), "nothing to record under yet");

    let route = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");
    let recorded = post(&client, &route("record"), &chat("read a")).await;
    let run = header(&recorded, "x-drsg-run").unwrap();
    let call = json!({"op": "call", "tool": "read", "arguments": {"path": "a"}});
    let decided = tool_op(&client, &base, call.clone()).await;
    assert_eq!(decided["action"], "forward", "{decided}");
    let result =
        json!({"content": [{"type": "text", "text": "A!"}], "structuredContent": {"size": 2}});
    let kept = tool_op(
        &client,
        &base,
        json!({"op": "result", "ticket": decided["ticket"],
        "tool": "read", "arguments": {"path": "a"}, "result": result}),
    )
    .await;
    assert_eq!(kept["recorded"], true, "{kept}");
    tool_op(
        &client,
        &base,
        json!({"op": "server", "initialize": {"serverInfo": {"name": "fs"}},
        "tools": {"tools": [{"name": "read"}]}}),
    )
    .await;
    let shake = tool_op(&client, &base, json!({"op": "handshake"})).await;
    assert_eq!(shake["tools"]["tools"][0]["name"], "read");

    post(&client, &route("replay"), &chat("read a")).await;
    let served = tool_op(&client, &base, call.clone()).await;
    assert_eq!(served["action"], "serve", "{served}");
    assert_eq!(
        served["result"]["structuredContent"]["size"], 2,
        "as recorded"
    );
    assert_eq!(served["result"]["_meta"]["drsg"]["derived"], false);
    assert!(
        served["recorded"].get("_meta").is_none(),
        "kept as recorded"
    );

    post(&client, &route("strict"), &chat("read a")).await;
    let other = json!({"op": "call", "tool": "read", "arguments": {"path": "b"}});
    let refused = tool_op(&client, &base, other.clone()).await;
    assert_eq!(refused["action"], "refuse", "{refused}");
    post(&client, &route(&format!("pin:{run}")), &chat("read a")).await;
    assert_eq!(
        tool_op(&client, &base, call.clone()).await["action"],
        "serve",
        "the pinned run's own result"
    );
    let pinned = tool_op(&client, &base, other.clone()).await;
    assert_eq!(
        pinned["action"], "refuse",
        "a pinned replay runs no tool: {pinned}"
    );
    post(&client, &route("replay"), &chat("read a")).await;
    assert_eq!(
        tool_op(&client, &base, other).await["action"],
        "forward",
        "a replay goes live"
    );
    let bad = post(
        &client,
        &format!("{base}/replay/demo/tool/fs"),
        &json!({"op": "nope"}),
    )
    .await;
    assert_eq!(bad.status(), 422);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_result_no_proxy_saw_is_read_back_from_the_conversation() {
    let (upstream, _seen) = stub(asks_to_read());
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let route = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");
    post(&client, &route("record"), &chat("read a")).await;
    let mut told = chat("read a");
    told["messages"].as_array_mut().unwrap().extend([
        asks_to_read()["choices"][0]["message"].clone(),
        json!({"role": "tool", "tool_call_id": "call_1", "content": "A, as the model saw it"}),
    ]);
    post(&client, &route("record"), &told).await;
    post(&client, &route("replay"), &chat("read a")).await;
    let served = tool_op(
        &client,
        &base,
        json!({"op": "call", "tool": "read", "arguments": {"path": "a"}}),
    )
    .await;
    assert_eq!(served["action"], "serve", "{served}");
    assert_eq!(served["derived"], true);
    assert_eq!(
        served["result"]["content"][0]["text"],
        "A, as the model saw it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tool_route_client_reaches_this_machine_only() {
    let (upstream, _seen) = stub(asks_to_read());
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let op = |base: String, body: Value| {
        tokio::task::spawn_blocking(move || {
            dr_strange_web::replay::tool_op(&base, "demo", "fs", &body)
        })
    };
    let kept = json!({"op": "server", "initialize": {"v": 1}, "tools": {"tools": []}});
    assert_eq!(
        op(base.clone(), kept).await.unwrap().unwrap()["recorded"],
        true
    );
    let shake = op(base.clone(), json!({"op": "handshake"}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shake["initialize"]["v"], 1);
    let err = op(base.clone(), json!({"op": "nope"}))
        .await
        .unwrap()
        .unwrap_err();
    assert!(err.contains("422"), "{err}");
    let err = op("http://192.0.2.1:7700".into(), json!({}))
        .await
        .unwrap()
        .unwrap_err();
    assert!(err.contains("loopback only"), "{err}");
}

/// An HTTP MCP server: JSON for the handshake, an event stream for a call.
fn mcp_server() -> (String, Arc<Mutex<Vec<Seen>>>) {
    stub_by(|request| {
        let id = request["id"].clone();
        match request["method"].as_str() {
            Some("initialize") => (
                "application/json",
                json!({"jsonrpc": "2.0", "id": id, "result": {"serverInfo": {"name": "fs"}}})
                    .to_string(),
            ),
            Some("tools/list") => (
                "application/json",
                json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [{"name": "read"}]}})
                    .to_string(),
            ),
            Some("tools/call") => {
                let progress =
                    json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}});
                let done = json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "live A"}]}});
                (
                    "text/event-stream",
                    format!("event: message\ndata: {progress}\n\nevent: message\ndata: {done}\n\n"),
                )
            }
            _ => ("application/json", "{}".to_string()),
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn an_http_mcp_server_is_forwarded_recorded_then_stood_in_for_by_a_replay() {
    let (upstream, _) = stub(asks_to_read());
    let (tools_at, seen) = mcp_server();
    let mut config = Config::default();
    config.mcp.insert(
        "fs".into(),
        dr_strange_replay::config::McpServer {
            url: format!("{tools_at}/mcp"),
        },
    );
    let (base, db) = serve_config(&upstream, None, config);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let mcp = format!("{base}/replay/demo/mcp/fs");
    let rpc = |id: i64, method: &str, params: Value| json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let init = post(&client, &mcp, &rpc(1, "initialize", json!({}))).await;
    assert_eq!(
        init.json::<Value>().await.unwrap()["result"]["serverInfo"]["name"],
        "fs"
    );
    post(&client, &mcp, &rpc(2, "tools/list", json!({}))).await;
    let (kept_init, kept_tools) = dr_strange_replay::tools::server(
        &db,
        &dr_strange_replay::fold::RunsPlane::of("demo"),
        "fs",
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        (
            kept_init["serverInfo"]["name"].as_str(),
            kept_tools["tools"][0]["name"].as_str()
        ),
        (Some("fs"), Some("read"))
    );

    let route = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");
    post(&client, &route("record"), &chat("read a")).await;
    let read = rpc(
        3,
        "tools/call",
        json!({"name": "read", "arguments": {"path": "a"}}),
    );
    let live = post(&client, &mcp, &read).await;
    assert_eq!(
        header(&live, "content-type").as_deref(),
        Some("text/event-stream")
    );
    assert!(
        live.text().await.unwrap().contains("live A"),
        "relayed as the server sent it"
    );
    let reached = seen.lock().unwrap().len();

    post(&client, &route("strict"), &chat("read a")).await;
    let served: Value = post(&client, &mcp, &read).await.json().await.unwrap();
    assert_eq!(served["result"]["content"][0]["text"], "live A", "{served}");
    assert_eq!(served["result"]["_meta"]["drsg"]["derived"], false);
    let other = rpc(
        4,
        "tools/call",
        json!({"name": "read", "arguments": {"path": "b"}}),
    );
    let refused: Value = post(&client, &mcp, &other).await.json().await.unwrap();
    assert_eq!(refused["error"]["code"], dr_strange_replay::shim::REFUSED);
    assert_eq!(
        seen.lock().unwrap().len(),
        reached,
        "a strict replay never reached the server"
    );

    let unknown = post(&client, &format!("{base}/replay/demo/mcp/web"), &read).await;
    assert_eq!(unknown.status(), 404);
    let opened = client.get(&mcp).send().await.unwrap();
    assert_eq!(
        opened.text().await.unwrap(),
        "{}",
        "the server's own stream, relayed"
    );
    let other = post(
        &client,
        &mcp,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    assert_eq!(other.status(), 200, "anything else is forwarded");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ui_compares_runs_as_data_behind_the_token_check() {
    let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
        "message": {"role": "assistant", "content": "four"}}],
        "usage": {"prompt_tokens": 9, "completion_tokens": 1}});
    let (upstream, _) = stub(answer);
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let url = format!("{base}/replay/demo/record/openai/v1/chat/completions");
    for _ in 0..2 {
        assert_eq!(post(&client, &url, &chat("2+2?")).await.status(), 200);
    }
    let ask = |body: Value| {
        client
            .post(format!("{base}/runs/compare"))
            .header("origin", base.clone())
            .json(&body)
            .send()
    };

    let outside = client
        .post(format!("{base}/runs/compare"))
        .json(&json!({"plane": "demo"}))
        .send()
        .await
        .unwrap();
    assert_eq!(outside.status(), 401, "no token and not the local UI");

    let both = ask(json!({"plane": "demo", "a": "", "vs": ""}))
        .await
        .unwrap();
    assert_eq!(both.status(), 200);
    let report = both.json::<Value>().await.unwrap()["report"].clone();
    assert_eq!(report["plane"], "demo_runs");
    assert_eq!(
        (report["a"]["runs"].as_u64(), report["shared"].as_u64()),
        (Some(2), Some(2))
    );
    assert_eq!(report["distinct"], 1);
    assert_eq!(report["costs"][0]["metric"], "model calls");
    assert_eq!(report["checks"], json!([]));

    let none = ask(json!({"plane": "demo_runs", "a": "", "vs": "", "task": "no such task"}))
        .await
        .unwrap();
    let note = none.json::<Value>().await.unwrap();
    assert!(
        note["note"].as_str().unwrap().contains("no task matches"),
        "{note}"
    );

    let bad = ask(json!({"plane": "demo", "a": "fast", "vs": ""}))
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    assert!(bad.text().await.unwrap().contains("`fast`"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_answer_is_relayed_under_a_raised_limit_and_failed_naming_the_setting_under_a_lower()
{
    let answer = json!({"id": "chatcmpl-1", "model": "m", "choices": [{"finish_reason": "stop",
        "message": {"role": "assistant", "content": "late"}}]});
    let slow = move |_: &Value| {
        std::thread::sleep(Duration::from_millis(2_500));
        ("application/json", answer.to_string())
    };
    let secs = |s| TimeoutSecs::try_from(s).unwrap();
    let client = reqwest::Client::new();

    let (upstream, _) = stub_by(slow.clone());
    let lower = Config {
        upstream_timeout_secs: secs(1),
        ..Config::default()
    };
    let (base, _db) = serve_config(&upstream, None, lower);
    wait_ready(&client, &base).await;
    let url = format!("{base}/replay/demo/record/openai/v1/chat/completions");
    let failed = post(&client, &url, &chat("slow?")).await;
    assert_eq!(failed.status(), 504);
    let message = failed.json::<Value>().await.unwrap()["error"]["message"].clone();
    let message = message.as_str().unwrap();
    assert!(message.contains("within 1 s"), "{message}");
    assert!(
        message.contains("[replay] upstream_timeout_secs"),
        "{message}"
    );

    let (upstream, _) = stub_by(slow);
    let mut raised = Config {
        upstream_timeout_secs: secs(1),
        ..Config::default()
    };
    raised.upstream.openai_timeout_secs = Some(secs(10));
    let (base, _db) = serve_config(&upstream, None, raised);
    wait_ready(&client, &base).await;
    let url = format!("{base}/replay/demo/record/openai/v1/chat/completions");
    let relayed = post(&client, &url, &chat("slow?")).await;
    assert_eq!(relayed.status(), 200);
    let body = relayed.json::<Value>().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "late");
}

/// A provider that asks each new conversation to `read` `a`, under a call id
/// of its own, and answers a tool's result with `done`.
fn reads_then_done() -> (String, Arc<Mutex<Vec<Seen>>>) {
    let issued = std::sync::atomic::AtomicUsize::new(0);
    stub_by(move |body| {
        let after_tool = body["messages"]
            .as_array()
            .and_then(|m| m.last())
            .is_some_and(|m| m["role"] == "tool");
        let message = if after_tool {
            json!({"role": "assistant", "content": "done"})
        } else {
            let n = issued.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": format!("call_{n}"),
                "type": "function", "function": {"name": "mcp__fs__read", "arguments": "{\"path\":\"a\"}"}}]})
        };
        let answer = json!({"id": "chatcmpl-t", "model": "m", "choices": [{"finish_reason": "stop", "message": message}]});
        ("application/json", answer.to_string())
    })
}

/// An agent's first question, in its own role.
fn as_role(role: &str) -> Vec<Value> {
    vec![
        json!({"role": "system", "content": role}),
        json!({"role": "user", "content": "read a"}),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_sharing_a_plane_each_get_their_own_tool_results_back_though_recorded_crossed() {
    let (upstream, _seen) = reads_then_done();
    let (base, _db) = serve(&upstream);
    let client = reqwest::Client::new();
    wait_ready(&client, &base).await;
    let chat_url = |policy: &str| format!("{base}/replay/demo/{policy}/openai/v1/chat/completions");
    let ask = |messages: &Vec<Value>| json!({"model": "m", "messages": messages});
    let read = |session: &str| json!({"op": "call", "tool": "read", "arguments": {"path": "a"}, "session": session});
    let said = |text: &str| json!({"content": [{"type": "text", "text": text}]});
    post(
        &client,
        &format!("{base}/replay/demo/run/group"),
        &json!({}),
    )
    .await;

    let mut agents = Vec::new();
    for role in ["a reporter", "an advisor"] {
        let mut messages = as_role(role);
        let answer: Value = post(&client, &chat_url("record"), &ask(&messages))
            .await
            .json()
            .await
            .unwrap();
        messages.push(answer["choices"][0]["message"].clone());
        agents.push(messages);
    }
    let first = tool_op(&client, &base, read("one")).await;
    let second = tool_op(&client, &base, read("two")).await;
    // The advisor's answer came last, so the first call is claimed for it: each result lands on the other agent.
    for (decided, text) in [(&first, "for the reporter"), (&second, "for the advisor")] {
        let op = json!({"op": "result", "ticket": decided["ticket"], "tool": "read",
            "arguments": {"path": "a"}, "result": said(text)});
        assert_eq!(tool_op(&client, &base, op).await["recorded"], true);
    }
    for (messages, text) in agents
        .iter_mut()
        .zip(["for the reporter", "for the advisor"])
    {
        let id = messages[2]["tool_calls"][0]["id"].clone();
        messages.push(json!({"role": "tool", "tool_call_id": id, "content": text}));
        let done = post(&client, &chat_url("record"), &ask(messages)).await;
        assert_eq!(done.status(), 200);
    }

    post(
        &client,
        &format!("{base}/replay/demo/run/again"),
        &json!({}),
    )
    .await;
    for (role, text) in [
        ("a reporter", "for the reporter"),
        ("an advisor", "for the advisor"),
    ] {
        let replayed = post(&client, &chat_url("pin-prefix:group"), &ask(&as_role(role))).await;
        assert_eq!(
            header(&replayed, "x-drsg-served").as_deref(),
            Some("replay")
        );
        let served = tool_op(&client, &base, read(role)).await;
        assert_eq!(served["action"], "serve", "{served}");
        assert_eq!(
            served["result"]["content"][0]["text"], text,
            "{role}: {served}"
        );
    }
}
