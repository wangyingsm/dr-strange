//! Recorded runs folded into a `<name>_runs` plane.
//!
//! Each run is a path `Task → Env → Msg → Msg …`. Every node is keyed by its
//! content and its parent, so runs that said the same thing share nodes and the
//! tree forks where they first differ. What differs per run — tokens, model,
//! request ids, timestamps — lives on the run's own `NEXT` edges, one per hop.
//! A `Run` node holds the run's totals and points at its task (`OF`) and at its
//! last message (`ENDS`).
//!
//! Folding is idempotent per run: a run whose key the plane already holds is
//! left as it is and counted as present. The export carries no latency, so
//! none is recorded.

use ahash::AHashSet;
use dr_strange_core::{
    BulkEdge, BulkNode, Database, Error as StoreError, OnConflict, PlaneHandle, PropDesc,
    PropValue, Properties, WriteTxn,
};

use crate::canon::{Message, NodeKey};
use crate::claude_code::{Export, Skipped, Thread};
use crate::error::Result;
use crate::rev::Stamp;
use crate::sig::Signatures;
use crate::wire::{Request, Response, Usage};

/// The edge from a node to the next one on a run's path.
pub const NEXT: &str = "NEXT";
/// The edge from a run to its task.
pub const OF: &str = "OF";
/// The edge from a run to its last message.
pub const ENDS: &str = "ENDS";

const TASK: &[&str] = &["Task"];
const ENV: &[&str] = &["Env"];
const MSG: &[&str] = &["Msg"];
pub(crate) const RUN: &[&str] = &["Run"];

/// The plane a repository's runs are folded into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunsPlane(String);

impl RunsPlane {
    /// The runs plane of the code plane `name`: `<name>_runs`.
    pub fn of(name: &str) -> Self {
        Self(format!("{name}_runs"))
    }

    /// The plane a reader named: a runs plane as it is, a code plane's beside it.
    pub fn named(name: &str) -> Self {
        if name.ends_with("_runs") {
            Self(name.to_string())
        } else {
            Self::of(name)
        }
    }

    /// Opens the plane, saying how to fill it when it does not exist.
    pub fn open<'db>(&self, db: &'db Database) -> Result<PlaneHandle<'db>> {
        match db.plane(&self.0) {
            Err(StoreError::NotFound(_)) => Err(crate::Error::NoRuns(self.0.clone())),
            other => Ok(other?),
        }
    }

    /// The plane's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The code plane it sits beside.
    pub fn code(&self) -> &str {
        self.0.strip_suffix("_runs").unwrap_or(&self.0)
    }
}

/// Where a run was recorded from (`claude-code`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source(&'static str);

impl Source {
    /// Claude Code's raw API body export.
    pub const CLAUDE_CODE: Source = Source("claude-code");
    /// Codex's rollout-trace bundles.
    pub const CODEX: Source = Source("codex");
    /// CodeBuddy Code's raw API bodies.
    pub const CODEBUDDY: Source = Source("codebuddy");
    /// The Vercel AI SDK's call spans: OpenCode, and any app on the SDK.
    pub const AI_SDK: Source = Source("ai-sdk");
    /// pi's session files.
    pub const PI: Source = Source("pi");
    /// Calls recorded as they passed through `drsg serve`.
    pub const PROXY: Source = Source("proxy");

    /// The source as stored.
    pub fn as_str(self) -> &'static str {
        self.0
    }
}

/// What one fold takes in: an export, where it came from, and how its steps are signed.
#[derive(Debug, Clone, Copy)]
pub struct Import<'a> {
    /// What recorded it.
    pub source: Source,
    /// The runs read.
    pub export: &'a Export,
    /// The `[replay.signature]` rules each answer's `sig` is taken under.
    pub signatures: &'a Signatures,
    /// The agent's commit the runs were made at, when it is known.
    pub rev: Option<&'a str>,
}

impl<'a> Import<'a> {
    /// An import whose steps are signed with no rules of the user's.
    pub fn plain(source: Source, export: &'a Export) -> Self {
        Self {
            source,
            export,
            signatures: Signatures::none_ref(),
            rev: None,
        }
    }
}

/// Whether a fold writes, or only says what it would write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Count what would be written; touch nothing, not even the plane.
    #[default]
    Preview,
    /// Write it.
    Apply,
}

/// What a fold wrote, or would write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Folded {
    /// Whether it was written.
    pub mode: Mode,
    /// Runs added.
    pub added: usize,
    /// Runs the plane already held, left as they were.
    pub present: usize,
    /// Nodes created; shared prefixes are not created twice.
    pub nodes: u64,
    /// Edges created.
    pub edges: u64,
}

impl Folded {
    /// A report for a person: the counts, then every call the reader skipped.
    pub fn render(&self, plane: &RunsPlane, skipped: &[Skipped]) -> String {
        let mut out = format!(
            "{} run(s) added, {} already present: {} node(s), {} edge(s) into `{}`\n",
            self.added,
            self.present,
            self.nodes,
            self.edges,
            plane.as_str()
        );
        if !skipped.is_empty() {
            out.push_str(&format!("{} call(s) skipped:\n", skipped.len()));
            for s in skipped {
                out.push_str(&format!("  {}: {}\n", s.request_id, s.reason));
            }
        }
        if self.mode == Mode::Preview && self.added > 0 {
            out.push_str("dry run: nothing written; pass --apply to write\n");
        }
        out
    }
}

/// Folds every thread of an import into `plane`, creating the plane on apply.
pub fn fold(db: &Database, plane: &RunsPlane, import: &Import<'_>, mode: Mode) -> Result<Folded> {
    let existing = match db.plane(plane.as_str()) {
        Ok(handle) => Some(handle),
        Err(StoreError::NotFound(_)) => None,
        Err(e) => return Err(e.into()),
    };
    let held = |key: &NodeKey| -> Result<bool> {
        Ok(match &existing {
            Some(h) => h.node_by_key(key.as_str())?.is_some(),
            None => false,
        })
    };
    let mut batch = Batch::default();
    let mut folded = Folded {
        mode,
        ..Folded::default()
    };
    for thread in &import.export.threads {
        let Some(run) = run_key(import.source, thread) else {
            continue;
        };
        if held(&run)? {
            folded.present += 1;
            continue;
        }
        batch.run(&run, import, thread);
        folded.added += 1;
    }
    if folded.added == 0 {
        return Ok(folded);
    }
    if mode == Mode::Preview {
        for node in &batch.nodes {
            folded.nodes += u64::from(!held(&node.key)?);
        }
        folded.edges = batch.edges.len() as u64;
        return Ok(folded);
    }
    let handle = match existing {
        Some(handle) => handle,
        None => db.create_plane(plane.as_str(), props([("kind", s("runs"))]))?,
    };
    let mut txn = handle.write()?;
    let (nodes, edges) = batch.upsert(&mut txn)?;
    txn.commit()?;
    folded.nodes = nodes;
    folded.edges = edges;
    Ok(folded)
}

/// Opens `plane`, creating it when it does not exist.
pub(crate) fn open_or_create<'db>(
    db: &'db Database,
    plane: &RunsPlane,
) -> Result<PlaneHandle<'db>> {
    match db.plane(plane.as_str()) {
        Err(StoreError::NotFound(_)) => {
            match db.create_plane(plane.as_str(), props([("kind", s("runs"))])) {
                // Another call created it since the lookup.
                Err(StoreError::PlaneExists(_)) => Ok(db.plane(plane.as_str())?),
                created => Ok(created?),
            }
        }
        other => Ok(other?),
    }
}

/// A run's key: its source, its session and its first request.
fn run_key(source: Source, thread: &Thread) -> Option<NodeKey> {
    let first = thread.exchanges.first()?;
    Some(NodeKey::of(
        "run",
        &[source.as_str(), &thread.session, &first.request_id],
    ))
}

pub(crate) struct Node {
    pub(crate) key: NodeKey,
    labels: &'static [&'static str],
    props: Properties,
}

struct Edge {
    src: NodeKey,
    dst: NodeKey,
    ty: &'static str,
    props: Properties,
}

/// Nodes and edges for one write, each node queued once however many runs share it.
#[derive(Default)]
pub(crate) struct Batch {
    seen: AHashSet<NodeKey>,
    pub(crate) nodes: Vec<Node>,
    edges: Vec<Edge>,
}

impl Batch {
    /// Writes the batch, keeping every node the plane already holds; returns
    /// the nodes and edges created.
    pub(crate) fn upsert(self, txn: &mut WriteTxn<'_>) -> Result<(u64, u64)> {
        let (node_heads, node_props): (Vec<_>, Vec<_>) = self
            .nodes
            .into_iter()
            .map(|n| ((n.key, n.labels), n.props))
            .unzip();
        let nodes = node_heads
            .iter()
            .zip(node_props)
            .map(|((key, labels), props)| BulkNode {
                external_key: Some(key.as_str()),
                labels,
                props,
            })
            .collect();
        let (edge_heads, edge_props): (Vec<_>, Vec<_>) = self
            .edges
            .into_iter()
            .map(|e| ((e.src, e.dst, e.ty), e.props))
            .unzip();
        let edges = edge_heads
            .iter()
            .zip(edge_props)
            .map(|((src, dst, ty), props)| BulkEdge {
                src_key: src.as_str(),
                dst_key: dst.as_str(),
                ty,
                props,
            })
            .collect();
        let stats = txn.bulk_upsert(nodes, edges, OnConflict::Skip)?;
        Ok((stats.nodes, stats.edges))
    }

    pub(crate) fn node(
        &mut self,
        key: &NodeKey,
        labels: &'static [&'static str],
        props: Properties,
    ) {
        if self.seen.insert(key.clone()) {
            self.nodes.push(Node {
                key: key.clone(),
                labels,
                props,
            });
        }
    }

    pub(crate) fn edge(
        &mut self,
        src: &NodeKey,
        dst: &NodeKey,
        ty: &'static str,
        props: Properties,
    ) {
        self.edges.push(Edge {
            src: src.clone(),
            dst: dst.clone(),
            ty,
            props,
        });
    }

    fn run(&mut self, run: &NodeKey, import: &Import<'_>, thread: &Thread) {
        let source = import.source;
        let hop = |fired: &[String]| {
            let mut p = props([("run", s(run.as_str())), ("source", s(source.as_str()))]);
            if !fired.is_empty() {
                p.extend(props([("rules", s(&fired.join(",")))]));
            }
            p
        };
        let first = &thread.exchanges[0].request;
        let (task, env) = self.opening(&thread.task().unwrap_or_default(), first);
        self.edge(&task, &env, NEXT, hop(&first.system_rules));

        let mut at = env;
        let mut total = Usage::default();
        let mut env_changes = 0_i64;
        for (i, ex) in thread.exchanges.iter().enumerate() {
            if i > 0 && changes_env(&ex.request, first) {
                env_changes += 1;
            }
            for (msg, fired) in ex.request.messages.iter().zip(&ex.request.rules) {
                at = self.msg(&at, msg, hop(fired));
            }
            let u = ex.response.usage;
            total = Usage {
                input: total.input + u.input,
                output: total.output + u.output,
                cache_read: total.cache_read + u.cache_read,
                cache_write: total.cache_write + u.cache_write,
            };
            let mut call = hop(&ex.response.rules);
            call.extend(answer(
                import.signatures,
                &ex.request,
                &ex.response,
                &ex.request_id,
                &ex.at,
            ));
            at = self.msg(&at, &ex.response.message, call);
        }

        let last = &thread.exchanges[thread.exchanges.len() - 1];
        let mut summary = props([
            ("source", s(source.as_str())),
            ("session", s(&thread.session)),
            ("started", s(&thread.exchanges[0].at)),
            ("ended", s(&last.at)),
            ("calls", int(thread.exchanges.len() as u64)),
            ("env_changes", PropValue::Int(env_changes)),
            ("model", opt(last.response.model.as_deref())),
        ]);
        summary.extend(usage(total));
        if let Some(rules) = &import.export.rules {
            summary.extend(props([("rules", s(rules))]));
        }
        if let Some(sig_rules) = import.signatures.fingerprint() {
            summary.extend(props([("sig_rules", s(&sig_rules))]));
        }
        for (key, value) in import
            .rev
            .map(|r| Stamp::at(r).entries())
            .unwrap_or_default()
        {
            summary.extend(props([(key, s(&value))]));
        }
        self.node(run, RUN, summary);
        self.edge(run, &task, OF, Properties::new());
        self.edge(run, &at, ENDS, Properties::new());
    }

    /// Queues a run's task and environment, returning their keys.
    pub(crate) fn opening(&mut self, task_text: &str, first: &Request) -> (NodeKey, NodeKey) {
        let task = NodeKey::of("task", &[task_text]);
        self.node(&task, TASK, props([("text", s(task_text))]));
        let env = env_key(&task, first);
        let system = first
            .system
            .as_ref()
            .map(Message::content)
            .unwrap_or_default();
        let tools = format!("[{}]", first.tools.join(","));
        self.node(
            &env,
            ENV,
            props([("system", s(&system)), ("tools", s(&tools))]),
        );
        (task, env)
    }

    pub(crate) fn msg(&mut self, parent: &NodeKey, msg: &Message, hop: Properties) -> NodeKey {
        let key = NodeKey::child(parent, msg);
        self.node(
            &key,
            MSG,
            props([
                ("role", s(msg.role.as_str())),
                ("content", s(&msg.content())),
            ]),
        );
        self.edge(parent, &key, NEXT, hop);
        key
    }
}

/// The key of the environment `request` runs `task` in.
pub(crate) fn env_key(task: &NodeKey, request: &Request) -> NodeKey {
    let system = request
        .system
        .as_ref()
        .map(Message::content)
        .unwrap_or_default();
    let tools = format!("[{}]", request.tools.join(","));
    NodeKey::of("env", &[task.as_str(), &system, &tools])
}

/// An answer hop's own properties: its signature, ids, time, the model its
/// request named and the one its response reported, and cost.
pub(crate) fn answer(
    signatures: &Signatures,
    request: &Request,
    response: &Response,
    request_id: &str,
    at: &str,
) -> Properties {
    let mut call = Properties::new();
    if let Some(sig) = signatures.of(&response.message) {
        call.extend(props([("sig", s(sig.as_str()))]));
    }
    call.extend(props([
        ("request_id", s(request_id)),
        ("at", s(at)),
        ("stop_reason", opt(response.stop_reason.as_deref())),
        ("model", opt(response.model.as_deref())),
        ("request_model", opt(request.model.as_deref())),
    ]));
    call.extend(usage(response.usage));
    call
}

/// Whether a later request names a system prompt or tools other than the first's.
pub(crate) fn changes_env(req: &Request, first: &Request) -> bool {
    let system = req.system.as_ref().filter(|m| !m.blocks.is_empty());
    let changed_system = system.is_some_and(|m| Some(m) != first.system.as_ref());
    let changed_tools = !req.tools.is_empty() && req.tools != first.tools;
    changed_system || changed_tools
}

pub(crate) fn usage(u: Usage) -> Properties {
    props([
        ("input_tokens", int(u.input)),
        ("output_tokens", int(u.output)),
        ("cache_read_tokens", int(u.cache_read)),
        ("cache_write_tokens", int(u.cache_write)),
    ])
}

pub(crate) fn props<const N: usize>(pairs: [(&str, PropValue); N]) -> Properties {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), PropDesc::new(v)))
        .collect()
}

pub(crate) fn s(v: &str) -> PropValue {
    PropValue::Str(v.to_string())
}

pub(crate) fn opt(v: Option<&str>) -> PropValue {
    v.map_or(PropValue::Null, s)
}

pub(crate) fn int(v: u64) -> PropValue {
    PropValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}
