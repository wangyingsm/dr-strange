//! `drsg replay mcp`: the stdio MCP shim, run where an agent's config named a
//! tool server's command. [`dr_strange_replay::shim`] decides what each
//! message becomes; this module moves the bytes: the agent's standard input
//! and output, and the server's, started when the shim first needs it.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;

use anyhow::{Context, Result};
use dr_strange_replay::shim::{Effect, Route, Shim};
use serde_json::Value;

/// What `replay mcp` is asked to run.
pub struct McpShim<'a> {
    /// The running drsg, as `http://host:port`.
    pub base: &'a str,
    /// The plane whose runs the calls belong to.
    pub plane: &'a str,
    /// The server's name, as the agent's config gives it.
    pub name: &'a str,
    /// Answer the handshake from the plane, and start the server only when needed.
    pub stand_in: bool,
    /// The server's command and its arguments.
    pub command: &'a [String],
}

/// The tool route of a running drsg.
struct Http<'a>(&'a McpShim<'a>);

impl Route for Http<'_> {
    fn op(&self, body: Value) -> Result<Value, String> {
        dr_strange_web::replay::tool_op(self.0.base, self.0.plane, self.0.name, &body)
    }
}

/// Runs the shim over this process's standard input and output.
pub fn run(shim: &McpShim<'_>) -> Result<()> {
    let stdin = BufReader::new(std::io::stdin());
    let mut stdout = std::io::stdout();
    relay(shim, &Http(shim), stdin, &mut stdout)
}

/// A line from either side, or that side closing.
enum Event {
    Agent(String),
    Server(String),
    AgentClosed,
    ServerClosed,
}

/// Relays one session between `agent_in`/`agent_out` and the server.
pub fn relay(
    shim: &McpShim<'_>,
    route: &dyn Route,
    agent_in: impl BufRead + Send + 'static,
    agent_out: &mut dyn Write,
) -> Result<()> {
    anyhow::ensure!(
        !shim.command.is_empty(),
        "name the server's command after `--`"
    );
    let (tx, rx) = mpsc::channel();
    let agent = tx.clone();
    std::thread::spawn(move || {
        for line in agent_in.lines() {
            let Ok(line) = line else { break };
            if agent.send(Event::Agent(line)).is_err() {
                return;
            }
        }
        let _ = agent.send(Event::AgentClosed);
    });
    let mut state = Shim::new(route, shim.stand_in);
    let mut server: Option<Child> = None;
    let mut input: Option<ChildStdin> = None;
    while let Ok(event) = rx.recv() {
        let effects = match event {
            Event::Agent(line) => match serde_json::from_str(&line) {
                Ok(msg) => state.from_agent(msg),
                Err(_) => raw(input.as_mut(), &line),
            },
            Event::Server(line) => match serde_json::from_str(&line) {
                Ok(msg) => state.from_server(msg),
                Err(_) => {
                    writeln!(agent_out, "{line}")?;
                    agent_out.flush()?;
                    Vec::new()
                }
            },
            Event::AgentClosed if server.is_some() => {
                input = None;
                continue;
            }
            Event::AgentClosed | Event::ServerClosed => break,
        };
        for effect in effects {
            match effect {
                Effect::Start => {
                    let (child, stdin) = start(shim.command, &tx)?;
                    server = Some(child);
                    input = Some(stdin);
                }
                Effect::Agent(msg) => {
                    writeln!(agent_out, "{msg}")?;
                    agent_out.flush()?;
                }
                Effect::Server(msg) => {
                    if let Some(stdin) = &mut input {
                        writeln!(stdin, "{msg}")?;
                        stdin.flush()?;
                    }
                }
                Effect::Note(note) => eprintln!("drsg replay mcp: {note}"),
            }
        }
    }
    drop(input);
    if let Some(mut child) = server {
        let _ = child.wait();
    }
    Ok(())
}

/// A line that is not JSON, passed to the server as it came.
fn raw(server: Option<&mut ChildStdin>, line: &str) -> Vec<Effect> {
    if let Some(stdin) = server {
        let _ = writeln!(stdin, "{line}").and_then(|()| stdin.flush());
    }
    Vec::new()
}

/// Starts the server, its output read into `tx` line by line.
fn start(command: &[String], tx: &mpsc::Sender<Event>) -> Result<(Child, ChildStdin)> {
    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("starting `{}`", command.join(" ")))?;
    let stdin = child.stdin.take().context("the server's input")?;
    let stdout = child.stdout.take().context("the server's output")?;
    let tx = tx.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(Event::Server(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Event::ServerClosed);
    });
    Ok((child, stdin))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::json;

    use super::*;

    /// A route that forwards every call and keeps `handshake`.
    struct Forward(Value);

    impl Route for Forward {
        fn op(&self, body: Value) -> Result<Value, String> {
            Ok(match body["op"].as_str() {
                Some("handshake") => self.0.clone(),
                _ => json!({"action": "forward"}),
            })
        }
    }

    /// A server that answers every line it reads as the request with `id` 1.
    fn echo() -> Vec<String> {
        let script = r#"while IFS= read -r l; do printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}'; done"#;
        vec!["sh".into(), "-c".into(), script.into()]
    }

    fn shim(command: &[String], stand_in: bool) -> McpShim<'_> {
        McpShim {
            base: "http://127.0.0.1:1",
            plane: "p",
            name: "fs",
            stand_in,
            command,
        }
    }

    fn lines(out: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(out)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn a_session_reaches_the_server_and_its_answer_reaches_the_agent() {
        let command = echo();
        let input =
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\nnot json\n";
        let mut out = Vec::new();
        relay(
            &shim(&command, false),
            &Forward(Value::Null),
            Cursor::new(input),
            &mut out,
        )
        .unwrap();
        let got = lines(&out);
        assert_eq!(
            got[0],
            json!({"jsonrpc": "2.0", "id": 1, "result": {"ok": true}})
        );
    }

    #[test]
    fn standing_in_answers_without_starting_the_server() {
        let command = vec!["/nonexistent/server".to_string()];
        let kept = json!({"initialize": {"serverInfo": {"name": "fs"}}, "tools": {"tools": []}});
        let input = "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"initialize\",\"params\":{}}\n";
        let mut out = Vec::new();
        relay(
            &shim(&command, true),
            &Forward(kept),
            Cursor::new(input),
            &mut out,
        )
        .unwrap();
        assert_eq!(lines(&out)[0]["result"]["serverInfo"]["name"], "fs");
    }

    #[test]
    fn a_server_that_cannot_start_or_no_command_is_an_error() {
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
        let missing = vec!["/nonexistent/server".to_string()];
        let err = relay(
            &shim(&missing, false),
            &Forward(Value::Null),
            Cursor::new(input),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("starting `/nonexistent/server`"),
            "{err:#}"
        );
        let err = relay(
            &shim(&[], false),
            &Forward(Value::Null),
            Cursor::new(""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("after `--`"), "{err}");
    }
}
