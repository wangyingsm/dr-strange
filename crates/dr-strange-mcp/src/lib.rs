//! The `dr-strange` MCP tool set (arch/06), transport-independent (ROADMAP
//! §10). [`DrStrange`] is the `rmcp` service: every tool is a thin call into
//! the core API, run on a blocking task so a long scan never stalls whatever
//! async runtime is driving the transport. Contains no database logic of its
//! own and no transport of its own — two hosts drive it today:
//!
//! - `drsg-mcp` (the `drsg-mcp` binary in this crate) serves it over stdio,
//!   one process per host, embedding the database file directly.
//! - `drsg serve` (`dr-strange-web`) mounts it at `/mcp` over Streamable
//!   HTTP, so several agent hosts can share one `Database` instead of each
//!   opening the file themselves.
//!
//! The `digest` tool (LLM ingestion, arch/07) reads provider API keys from
//! the server process's environment, never from params, regardless of host.
//!
//! [`relay`] is how the two hosts avoid contending: when a repository already
//! runs the second one, `drsg-mcp` forwards to it rather than opening the
//! same database, which one process at a time may do.

mod affected;
mod error;
mod recall;
pub mod relay;

pub use affected::{AffectedReq, affected_logic, affected_logic_in};
pub use error::McpError;
pub use recall::{Parsers, RecallReq, recall_logic, recall_logic_in};

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use anyhow::Result as AnyResult;
use dr_strange_core::attach::Remote;
use dr_strange_core::{
    AlgoBuilder, BulkNode, CyclesOptions, Database, Dir, HybridWeights, LogicalPlan,
    LouvainOptions, Metric, NodeId, PageRankOptions, PlaneHandle, PropDesc, PropValue, Properties,
    ShortestPathOptions, TopoOrder, TopoSortOptions, json,
};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json as jval};

/// The `rmcp` service: one instance per MCP session, each holding its own
/// clone of the shared `Arc<Database>` (cheap — the tool router is
/// stateless, built fresh from the same static table every time).
#[derive(Clone)]
pub struct DrStrange {
    db: Arc<Database>,
    tool_router: ToolRouter<Self>,
    digest: DigestTuning,
    /// Ceiling on tool bodies running at once — see [`DrStrange::with_tool_gate`].
    tools: Arc<Semaphore>,
    /// Embedding provider for writes, when the host configured one — see
    /// [`DrStrange::with_embed_provider`]. `None` leaves `write_nodes` writing
    /// exactly what it was given.
    embed: Option<EmbedProvider>,
    /// Whether `digest` may read a `path` the caller names — see
    /// [`DrStrange::with_local_files`]. Off unless the host says otherwise.
    local_files: bool,
    /// The source tree behind the graph, when the host attached one — what
    /// the `grep` tool searches. `serve watch` attaches its `--dir`.
    source_root: Option<std::path::PathBuf>,
    /// The preprocessors `recall` locates a symbol with — see [`DrStrange::with_parsers`].
    parsers: Arc<dyn Parsers>,
    /// Longest one tool call may take, queue included — see
    /// [`DrStrange::with_tool_deadline`]. `None` waits and runs without limit.
    deadline: Option<Duration>,
    /// How `wire` reads a plane another drsg serves — see
    /// [`DrStrange::with_remote`]. `None` leaves those attachments unread and
    /// named as such, which is any host holding no network client.
    remote: Option<Arc<dyn Remote>>,
    /// Every database this process serves — see [`DrStrange::with_instance`].
    /// `None` serves exactly [`DrStrange::db`], which is every host that
    /// mounts nothing.
    instance: Option<Arc<dr_strange_core::Instance>>,
    /// The one directory the `mount` tool may open a database from — see
    /// [`DrStrange::with_instance`]. `None` refuses mounting, which is every
    /// host that was granted no directory.
    mount_root: Option<std::path::PathBuf>,
}

/// How the host reaches an embedding provider. Only the *names* live here; the
/// key is read from the process environment when a call is made, never carried
/// in a request or in this struct.
#[derive(Debug, Clone)]
pub struct EmbedProvider {
    /// Preset name or base URL.
    pub provider: String,
    /// Embedding model, when the preset's default is not wanted.
    pub model: Option<String>,
    /// Environment variable holding the key.
    pub key_env: Option<String>,
}

impl EmbedProvider {
    /// The shape [`dr_strange_llm::wire_provider`] compares a request against.
    fn configured(&self) -> dr_strange_llm::ConfiguredProvider<'_> {
        dr_strange_llm::ConfiguredProvider {
            name: &self.provider,
            key_env: self.key_env.as_deref(),
        }
    }
}

/// Resolve a provider a **tool call** named. The rule is the web crate's
/// (`provider_for` there, [`dr_strange_llm::wire_provider`] for both): a
/// preset or exactly the provider the host configured, and the key's
/// environment variable is the provider's own, never the caller's pick.
/// `build_provider` accepts a base URL because the operator at their terminal
/// legitimately means one; a name that arrived over MCP must not reach it
/// unchecked, or the server POSTs — with a key from its own environment —
/// wherever the caller points it. Every tool that turns a request field into
/// a provider goes through here.
fn wire_provider<'a>(
    requested: Option<&'a str>,
    requested_key_env: Option<&str>,
    allow: Option<&'a EmbedProvider>,
) -> AnyResult<(&'a str, Option<&'a str>)> {
    Ok(dr_strange_llm::wire_provider(
        requested,
        requested_key_env,
        allow.map(EmbedProvider::configured),
    )?)
}

/// Digest knobs the host resolved, applied to the `digest` tool.
///
/// The stdio binary embeds its own database and has no config file, so it
/// keeps [`DigestTuning::default`]. A host that does have one — `drsg serve`,
/// whose `[digest]` section already steers `digest.run` over `/rpc` — passes
/// it through [`DrStrange::with_digest`], so the same server does not honour
/// an operator's `concurrency` on one surface and ignore it on the other.
#[derive(Debug, Clone, Copy)]
pub struct DigestTuning {
    /// Target chunk size in characters (paragraph-aware).
    pub chunk_chars: usize,
    /// Per-chunk extraction chat calls to run concurrently.
    pub concurrency: usize,
}

impl Default for DigestTuning {
    fn default() -> Self {
        Self {
            chunk_chars: 4000,
            concurrency: 8,
        }
    }
}

/// Tool bodies allowed to run at once when the host sets no explicit ceiling.
///
/// Every tool is a `spawn_blocking` unit of real work — a full-graph scan, a
/// bulk write, an LLM-fanning digest — so the bound is deliberately far below
/// the HTTP request ceiling, which counts cheap requests too.
pub const DEFAULT_TOOL_CONCURRENCY: usize = 16;

/// The preprocessors every session shares unless its host names others: the
/// default plugin store, loaded on first use and reloaded when it changes.
pub fn default_parsers() -> Arc<dyn Parsers> {
    static SHARED: std::sync::OnceLock<Arc<dyn Parsers>> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            Arc::new(std::sync::Mutex::new(dr_strange_llm::LivePlugins::new(
                dr_strange_llm::PluginConfig::default(),
            )))
        })
        .clone()
}

/// Longest one tool call may take — waiting for a slot and running — when the
/// host sets nothing. Generous, because a `digest` over a directory fans out
/// to a provider and legitimately runs for minutes; the point is that a call
/// ends, not that it ends quickly.
pub const DEFAULT_TOOL_DEADLINE: Duration = Duration::from_secs(300);

/// Environment override for [`DEFAULT_TOOL_DEADLINE`], in whole seconds; `0`
/// disables the deadline. Read when a [`DrStrange`] is built, so the stdio
/// binary — which has no config file — can be tuned the same way a served one
/// is through its host.
pub const ENV_TOOL_DEADLINE_SECS: &str = "DRSG_MCP_TOOL_DEADLINE_SECS";

/// The deadline the environment asks for, else the default — which a value
/// that is not a count also falls back to, with a warning: a typo should not
/// silently remove the bound, and building a [`DrStrange`] cannot fail. The
/// error is there for a caller that would rather refuse to start, and for the
/// day this decides differently.
pub fn tool_deadline_from_env() -> Option<Duration> {
    match deadline_try_from(std::env::var(ENV_TOOL_DEADLINE_SECS).ok().as_deref()) {
        Ok(deadline) => deadline,
        Err(e) => {
            tracing::warn!("{e}; falling back to the default");
            Some(DEFAULT_TOOL_DEADLINE)
        }
    }
}

/// Commits of history a database keeps when nothing says otherwise: enough
/// for the dashboard's time slider and an agent's "what did this look like
/// before that change" to have somewhere to go, while keeping the store close
/// to the size of what it currently holds. The one figure `drsg serve`, the
/// rest of the CLI and the stdio binary all open with — the web crate's
/// constant of the same name is this one.
pub const DEFAULT_RETAIN_COMMITS: u64 = 20;

/// Environment override for [`DEFAULT_RETAIN_COMMITS`], read by the stdio
/// binary — which has no config file — so a store it writes through
/// (`write_nodes`, `write_edges`, `cypher`, `digest`) is compacted under the
/// same policy a served one is, rather than keeping every version forever.
/// `0` keeps everything, as `[server] retain_commits = 0` does.
pub const ENV_RETAIN_COMMITS: &str = "DRSG_RETAIN_COMMITS";

/// The retention `value` — the environment's reading of
/// [`ENV_RETAIN_COMMITS`], if any — asks for, in `Database::set_retention`'s
/// encoding: `None` is unbounded. Unset is the default; `0` is unbounded; a
/// value that is not a count is an error rather than a silent default, since
/// a typo here would quietly change what a compaction throws away.
pub fn retain_commits_try_from(value: Option<&str>) -> Result<Option<u64>, McpError> {
    match value {
        None => Ok(Some(DEFAULT_RETAIN_COMMITS)),
        Some(raw) => match raw.trim().parse::<u64>() {
            Ok(0) => Ok(None),
            Ok(commits) => Ok(Some(commits)),
            Err(_) => Err(McpError::RetainCommits {
                value: raw.to_string(),
            }),
        },
    }
}

/// [`tool_deadline_from_env`] on a value already read: unset is the default,
/// `0` removes the deadline, and anything else is an error rather than a
/// silent reading — the caller decides what to do with a misconfigured host.
fn deadline_try_from(value: Option<&str>) -> Result<Option<Duration>, McpError> {
    let Some(raw) = value else {
        return Ok(Some(DEFAULT_TOOL_DEADLINE));
    };
    match raw.trim().parse::<u64>() {
        Ok(0) => Ok(None),
        Ok(secs) => Ok(Some(Duration::from_secs(secs))),
        Err(_) => Err(McpError::ToolDeadline {
            value: raw.to_string(),
        }),
    }
}

impl DrStrange {
    pub fn new(db: Arc<Database>) -> Self {
        Self::with_digest(db, DigestTuning::default())
    }

    pub fn with_digest(db: Arc<Database>, digest: DigestTuning) -> Self {
        Self {
            db,
            tool_router: Self::tool_router(),
            digest,
            tools: Arc::new(Semaphore::new(DEFAULT_TOOL_CONCURRENCY)),
            embed: None,
            local_files: false,
            source_root: None,
            parsers: default_parsers(),
            deadline: tool_deadline_from_env(),
            remote: None,
            instance: None,
            mount_root: None,
        }
    }

    /// Bound one tool call, queue included; `None` removes the bound.
    ///
    /// Without it a call behind a full gate waits for as long as the calls
    /// ahead of it run, and a body that never returns holds its slot for
    /// good — the agent sees neither, only a call that does not come back.
    /// Past the deadline the call answers with a tool error naming it, so
    /// the agent can retry or do something else. A body already running is
    /// not cut short — blocking work cannot be — but it keeps its slot until
    /// it finishes, so the gate still counts it.
    pub fn with_tool_deadline(mut self, deadline: Option<Duration>) -> Self {
        self.deadline = deadline;
        self
    }

    /// Let `digest` read a document path the caller names.
    ///
    /// For the stdio server this is right: it runs on the agent's own machine,
    /// as that agent's user, and "digest this file" is the obvious thing to ask.
    /// For a shared `drsg serve` it would be an arbitrary-file-read primitive —
    /// an authenticated remote agent could name any path the server process can
    /// open, digest it into the graph, and read it back with a query. Off unless
    /// the host opts in, so the network transport cannot acquire it by accident.
    pub fn with_local_files(mut self, allowed: bool) -> Self {
        self.local_files = allowed;
        self
    }

    /// Embed nodes as they are written, using `provider`.
    ///
    /// Configured by the host rather than asked for per call, because an agent
    /// that forgets a flag writes silently unsearchable nodes — the failure
    /// this removes. The text is [`dr_strange_llm::entity_text`] and the vector
    /// lands in `embedding`, the same recipe and property `digest` uses, so an
    /// agent's writes and a digest's share one vector space and one index.
    ///
    /// A node that already carries `embedding` is left alone.
    pub fn with_embed_provider(mut self, provider: EmbedProvider) -> Self {
        self.embed = Some(provider);
        self
    }

    /// Attach the source tree the graph was parsed from, enabling the
    /// `grep` tool: literal text is the one question a graph should not
    /// pretend to answer, and with the tree attached it need not.
    pub fn with_source_root(mut self, root: std::path::PathBuf) -> Self {
        self.source_root = Some(root);
        self
    }

    /// Locate `recall`'s symbols with `parsers` instead of the default plugin store.
    pub fn with_parsers(mut self, parsers: Arc<dyn Parsers>) -> Self {
        self.parsers = parsers;
        self
    }

    /// Read attachments that name a URL with `remote`, rather than reporting
    /// them unread.
    pub fn with_remote(mut self, remote: Arc<dyn Remote>) -> Self {
        self.remote = Some(remote);
        self
    }

    /// Answer every tool across the databases `instance` serves, not just
    /// this one's (issue #44).
    ///
    /// The host passes the same instance its other surfaces hold, so a plane
    /// mounted over `db.mount` is reachable from a tool call in the same
    /// moment, without restarting anything.
    pub fn with_instance(
        mut self,
        instance: Arc<dr_strange_core::Instance>,
        mount_root: Option<std::path::PathBuf>,
    ) -> Self {
        self.instance = Some(instance);
        self.mount_root = mount_root;
        self
    }

    /// Share one tool-concurrency gate across every session.
    ///
    /// A host serving several sessions **must** pass the same `gate` to all of
    /// them: the per-instance default bounds one session, and MCP puts no limit
    /// on sessions, so an unshared gate bounds nothing in aggregate.
    ///
    /// Needed because the transport does not bound this. A tool call is
    /// answered as soon as it is *queued* — `create_stream` returns after
    /// `push_message`, so the HTTP response future resolves and tower's
    /// concurrency permit is released before the tool body has run at all.
    /// Without this gate an authenticated caller can pipeline unlimited
    /// concurrent scans or digests and `max_concurrent` bounds none of them.
    pub fn with_tool_gate(mut self, gate: Arc<Semaphore>) -> Self {
        self.tools = gate;
        self
    }
}

// ---- request payloads ----------------------------------------------------

fn default_plane() -> String {
    "startup".to_string()
}

#[derive(Deserialize, JsonSchema)]
struct PlaneOnly {
    /// Plane to operate in (default `startup`).
    #[serde(default = "default_plane")]
    plane: String,
}

#[derive(Deserialize, JsonSchema)]
struct GetNode {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// Node id (mutually exclusive with `key`).
    id: Option<u64>,
    /// External key (mutually exclusive with `id`).
    key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct Algo {
    /// Algorithm to run: `pagerank` | `components` | `shortest_path` |
    /// `louvain` | `toposort` | `cycles`.
    algo: String,
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// Restrict the run to nodes carrying this label (and edges among them).
    #[serde(default)]
    label: Option<String>,
    /// Max rows to return for pagerank/components/louvain (default 100).
    #[serde(default)]
    limit: Option<usize>,
    /// PageRank damping factor (default 0.85).
    #[serde(default)]
    damping: Option<f64>,
    /// PageRank iteration cap (default 20).
    #[serde(default)]
    max_iters: Option<u32>,
    /// PageRank convergence tolerance (default 1e-6).
    #[serde(default)]
    tolerance: Option<f64>,
    /// shortest_path: source node id (required for that algo).
    #[serde(default)]
    src: Option<u64>,
    /// shortest_path: destination node id (required for that algo).
    #[serde(default)]
    dst: Option<u64>,
    /// shortest_path/toposort: edge direction `out` | `in` | `both` (default
    /// `out`; toposort refuses `both`).
    #[serde(default)]
    dir: Option<String>,
    /// shortest_path: numeric edge property used as weight (default unit).
    #[serde(default)]
    weight: Option<String>,
    /// Louvain aggregation-level cap (default 10).
    #[serde(default)]
    max_levels: Option<u32>,
    /// Louvain minimum modularity gain to move a node.
    #[serde(default)]
    min_gain: Option<f64>,
    /// toposort/cycles: the one edge type to follow (default: every type,
    /// which an unrelated edge can then turn into a false cycle).
    #[serde(default)]
    edge_type: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct Hybrid {
    /// Query text: embedded for the vector channel, tokenized for keyword.
    query: String,
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// Label scope (required when the keyword channel is used).
    #[serde(default)]
    label: Option<String>,
    /// Enable the vector channel over this embedding property.
    #[serde(default)]
    vector_prop: Option<String>,
    /// Enable the BM25 keyword channel over this string property.
    #[serde(default)]
    keyword_prop: Option<String>,
    /// Vector metric: `cosine` (default) | `dot` | `l2`.
    #[serde(default)]
    metric: Option<String>,
    /// Enable the graph-proximity channel with this many hops.
    #[serde(default)]
    graph_hops: Option<u32>,
    /// Per-hop decay for the graph channel (default 0.5).
    #[serde(default)]
    graph_decay: Option<f32>,
    /// Weight of the vector channel in the fused score (default 1.0).
    #[serde(default)]
    w_vector: Option<f32>,
    /// Weight of the BM25 keyword channel (default 1.0).
    #[serde(default)]
    w_keyword: Option<f32>,
    /// Weight of the graph-proximity channel (default 1.0).
    #[serde(default)]
    w_graph: Option<f32>,
    /// Rows returned after fusing the channels (default 10).
    #[serde(default)]
    k: Option<usize>,
    /// Embedding provider for the vector channel: a preset or the provider
    /// the server was configured with (a base URL is refused); key from the
    /// server env.
    #[serde(default)]
    provider: Option<String>,
    /// Accepted only when it repeats the provider's own key variable; the
    /// server never reads a variable a caller names. The key never travels in
    /// params.
    #[serde(default)]
    key_env: Option<String>,
    /// Embedding model override; the provider's own default otherwise.
    #[serde(default)]
    embed_model: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct Ask {
    /// A natural-language question about the graph.
    question: String,
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// Return the generated plan without executing it.
    #[serde(default)]
    dry_run: bool,
    /// Total model turns including tool calls and repairs (default 20).
    #[serde(default)]
    max_attempts: Option<u32>,
    /// Safety row cap appended when the plan declares none (default 100).
    #[serde(default)]
    limit: Option<u64>,
    /// Chat provider: a preset (`openai`/`deepseek`/`qwen`/`ollama`) or the
    /// provider the server was configured with; a base URL is refused. Key
    /// from the server env.
    #[serde(default)]
    provider: Option<String>,
    /// Accepted only when it repeats the provider's own key variable; the
    /// server never reads a variable a caller names. The key never travels in
    /// params.
    #[serde(default)]
    key_env: Option<String>,
    /// Chat model override; the provider's own default otherwise.
    #[serde(default)]
    model: Option<String>,
    /// Embedding provider for the find_edge/find_entity grounding tools (should
    /// match how the plane was embedded). Omit to disable them (schema only).
    #[serde(default)]
    embed_provider: Option<String>,
    /// The same, for the embedding provider.
    #[serde(default)]
    embed_key_env: Option<String>,
    /// Embedding model override; the provider's own default otherwise.
    #[serde(default)]
    embed_model: Option<String>,
}

/// What `rebuild` takes: only which plane. The directory comes from the plane
/// itself, so a caller cannot aim a rebuild at a tree it was never built from.
#[derive(Deserialize, JsonSchema)]
struct Rebuild {
    /// The plane to rebuild.
    plane: String,
}

#[derive(Deserialize, JsonSchema)]
struct Digest {
    /// The document text to digest into a graph. Give this **or** `path`.
    #[serde(default)]
    text: String,
    /// Path to a document the *server* can read — Word, PowerPoint, Excel,
    /// OpenDocument, RTF, EPUB, CSV, PDF, Markdown or plain text — converted to
    /// Markdown before digesting.
    ///
    /// May also be a **directory**, walked and routed per file: source files
    /// are parsed into facts and documents become prose (ROADMAP §11). Reading
    /// a checkout this way is what makes it worth parsing — a plugin follows
    /// imports across the tree — which is also why it stays stdio-only.
    ///
    /// Only honoured by the stdio server, which runs on the same machine as the
    /// agent that spawned it. A shared `drsg serve` refuses it: reading any path
    /// the caller names would let an authenticated remote agent pull arbitrary
    /// server files into the graph and query them back out.
    #[serde(default)]
    path: Option<String>,
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// Write the result. Default `false` — a dry-run that returns the proposed
    /// nodes/edges for inspection (arch/07 §2: proposals, not mutations).
    #[serde(default)]
    apply: bool,
    /// Must be `true` alongside `apply` — applying a digest rewrites the
    /// plane against the document, which on a mirrored plane overwrites
    /// parser-owned nodes, so it is confirmed the way `drop_plane` is
    /// (arch/06 §3). A dry-run needs no confirmation.
    #[serde(default)]
    confirm: bool,
    /// Chat provider: preset (`openai`/`deepseek`/`qwen`/`ollama`) or the
    /// provider the server was configured with; a base URL is refused. API
    /// keys are read from the server's environment, never params.
    #[serde(default)]
    chat: Option<String>,
    /// Embedding provider, same rule (defaults to the chat provider).
    #[serde(default)]
    embed: Option<String>,
    /// Accepted only when it repeats the provider's own key variable; the
    /// server never reads a variable a caller names. The key never travels in
    /// params.
    #[serde(default)]
    key_env: Option<String>,
    /// The same, for the embedding provider.
    #[serde(default)]
    embed_key_env: Option<String>,
    /// Chat model override.
    #[serde(default)]
    model: Option<String>,
    /// Embedding model override.
    #[serde(default)]
    embed_model: Option<String>,
    /// Provenance: what the document is (recorded on every node/edge).
    #[serde(default)]
    source: Option<String>,
    /// Skip embedding generation.
    #[serde(default)]
    no_embed: bool,
    /// Link extracted entities to existing plane nodes via vector retrieval
    /// (default true). Off ⇒ every entity is proposed as new.
    #[serde(default)]
    link: Option<bool>,
    /// How thoroughly to clean up the extraction: `coarse` reconciles the
    /// label and edge-type vocabularies, `fine` (the default) also merges
    /// entities naming the same thing, `super` also re-reads every entity
    /// against all the passages mentioning it — most accurate, most costly.
    #[serde(default)]
    mode: Option<String>,
    /// `path` only: force a preprocessor by name (e.g. `rust`) instead of
    /// routing by file extension. A router that guesses is worse than one that
    /// asks. Ignored for `text`, which is always read as prose.
    #[serde(default)]
    handler: Option<String>,
    /// `path` only: store each parsed function's own source on its node, for
    /// retrieval. Default false — it is roughly a copy of the code in the graph.
    #[serde(default)]
    plugin_source: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
pub struct Traverse {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    pub plane: String,
    /// Start node id (or use `from_key`).
    pub from_id: Option<u64>,
    /// Start node by external key (or use `from_id`).
    pub from_key: Option<String>,
    /// `out` (default), `in`, or `both`.
    pub direction: Option<String>,
    /// Restrict to an edge type.
    pub edge_type: Option<String>,
    /// Fewest hops a reached node may be away (default 1).
    pub min: Option<u32>,
    /// Most hops to walk (default 1); above 1 the walk is multi-hop.
    pub max: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct Query {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// A serialized logical plan (same shape the CLI `query` accepts).
    plan: Value,
}

#[derive(Deserialize, JsonSchema)]
struct Cypher {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// A query in the openCypher-subset language, e.g.
    /// `MATCH (n:Person) WHERE n.age >= 30 RETURN n ORDER BY n.age DESC LIMIT 5`.
    query: String,
    /// Embedding provider for a text `SEARCH … NEAR "…"`: a preset or the
    /// provider the server was configured with (a base URL is refused); the
    /// server environment supplies the key. Defaults to `openai`.
    #[serde(default)]
    embed: Option<String>,
    /// Accepted only when it repeats the provider's own key variable; the
    /// server never reads a variable a caller names. The key never travels in
    /// params.
    #[serde(default)]
    embed_key_env: Option<String>,
    /// Embedding model. A preset supplies its own; a base URL has none, so it
    /// is required there for a text `SEARCH … NEAR "…"`.
    #[serde(default)]
    embed_model: Option<String>,
    /// Values for `$name` placeholders in the query, e.g. `{"min": 18}`.
    #[serde(default)]
    #[schemars(with = "crate::JsonObject")]
    params: serde_json::Map<String, Value>,
    /// Must be `true` for a statement that destroys — `DELETE` or `REMOVE` —
    /// as `drop_plane` requires (arch/06 §3). Additive writes (`CREATE`,
    /// `MERGE`, `SET`) need no confirmation.
    #[serde(default)]
    confirm: bool,
}

/// Free-form JSON object. Rendered as a full Schema object (`{"type":
/// "object"}`) so Gemini's strict converter accepts it — schemars renders
/// `serde_json::Map<String, Value>` as `additionalProperties: true`, a bare
/// boolean schema that Gemini rejects with `400 … Schema, true`. `with` here
/// changes only the *schema*; serde still deserializes `params` as a map.
struct JsonObject;

impl schemars::JsonSchema for JsonObject {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("JsonObject")
    }

    fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::Schema::try_from(serde_json::json!({
            "type": "object",
            "description": "Free-form JSON object for `$name` placeholders, e.g. {\"min\": 18}",
        }))
        .expect("static JSON schema is valid")
    }

    fn inline_schema() -> bool {
        true
    }
}

#[derive(Deserialize, JsonSchema)]
struct NodeInput {
    external_key: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    /// Property map in the JSON dialect (`{"$vector":[…]}`, `{"$desc","$value"}`).
    properties: Option<Value>,
}

#[derive(Deserialize, JsonSchema)]
struct WriteNodes {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// The nodes to create, each `{external_key?, labels, properties?}`.
    nodes: Vec<NodeInput>,
    /// What to do with a node whose `external_key` is already taken.
    #[serde(default)]
    on_conflict: OnConflictArg,
}

/// The JSON surface over the engine's [`dr_strange_core::OnConflict`], which
/// decides and applies all three. Separate only so `serde` and `schemars`
/// stay out of the engine's dependencies.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum OnConflictArg {
    /// Refuse the batch and write nothing. The default: a key already taken
    /// usually means the same facts are being written twice.
    #[default]
    Error,
    /// Keep the existing node as it is and drop the incoming one.
    Skip,
    /// Write the incoming properties over the existing node's, and its labels
    /// when the incoming node carries any. The node keeps its id, so edges
    /// already pointing at it are untouched; properties not mentioned are
    /// left alone.
    Update,
}

impl From<OnConflictArg> for dr_strange_core::OnConflict {
    fn from(c: OnConflictArg) -> Self {
        match c {
            OnConflictArg::Error => Self::Error,
            OnConflictArg::Skip => Self::Skip,
            OnConflictArg::Update => Self::Update,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct EdgeInput {
    src_key: String,
    dst_key: String,
    #[serde(rename = "type")]
    ty: String,
    /// Property map in the JSON dialect (`{"$vector":[…]}`, `{"$desc","$value"}`).
    properties: Option<Value>,
}

#[derive(Deserialize, JsonSchema)]
struct WriteEdges {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// The edges to create, each `{src_key, dst_key, type, properties?}`;
    /// both endpoint keys must already name a node.
    edges: Vec<EdgeInput>,
}

#[derive(Deserialize, JsonSchema)]
struct CreatePlane {
    /// Name for the new plane; it must not already exist here.
    name: String,
}

#[derive(Deserialize, JsonSchema)]
struct DropPlane {
    /// The plane to delete, with everything on it.
    name: String,
    /// Must be `true` — dropping a plane deletes everything on it (arch/06 §3).
    #[serde(default)]
    confirm: bool,
}

/// A tool request that names the plane to act on.
///
/// Every request carrying `plane` implements it, so one place resolves that
/// name across the databases this process serves (issue #44) and hands the
/// request on under the name the holding database knows it by.
trait Planed {
    /// The plane this request names, or `None` where naming one is optional
    /// and it did not.
    fn plane(&self) -> Option<&str>;
    fn set_plane(&mut self, to: String);
}

impl Planed for GrepReq {
    /// Unset means "whichever plane was parsed from the attached tree", which
    /// is this process's own database by construction — so there is nothing
    /// to resolve and the host answers.
    fn plane(&self) -> Option<&str> {
        self.plane.as_deref()
    }
    fn set_plane(&mut self, to: String) {
        self.plane = Some(to);
    }
}

macro_rules! planed {
    ($($t:ty),+ $(,)?) => {
        $(impl Planed for $t {
            fn plane(&self) -> Option<&str> {
                Some(&self.plane)
            }
            fn set_plane(&mut self, to: String) {
                self.plane = to;
            }
        })+
    };
}

planed!(
    Algo,
    Ask,
    AttachReq,
    AttachmentsReq,
    CompareReq,
    Cypher,
    DeployedReq,
    DetachReq,
    DiffReq,
    DivergeReq,
    Digest,
    FathomReq,
    ForgetReq,
    GetNode,
    HistoryReq,
    Hybrid,
    ImpactReq,
    PlaneOnly,
    Query,
    Rebuild,
    RunsReq,
    SearchReq,
    ShowReq,
    SnippetReq,
    StampReq,
    SymbolReq,
    TraceReq,
    Traverse,
    WireReq,
    WriteEdges,
    WriteNodes,
    crate::affected::AffectedReq,
    crate::recall::RecallReq
);

// ---- helpers -------------------------------------------------------------

/// Which trees the file-reading verbs (`grep`, `snippet`) may open.
///
/// Two sources name a tree: the one the host attached (`serve watch`'s
/// `--dir`, `[server] source_root`) and the `synced_root` a plane records on
/// itself. The first is the operator's choice and always readable. The second
/// is data — a plane property — so it is honoured as a tree of its own only
/// where the process already runs as the user whose files these are (stdio,
/// the CLI). On a shared server a plane root is readable only when it lies
/// inside the attached tree; otherwise a caller who can set a plane property
/// could point `snippet` at any directory the server can open.
#[derive(Debug, Clone, Copy, Default)]
pub struct TreeAccess<'a> {
    /// The tree the host attached, if any — and the one a plane recording
    /// none of its own falls back to.
    pub attached: Option<&'a std::path::Path>,
    /// The directory this process was granted to mount databases from
    /// (`[server] mount_root`, issue #44), if any.
    ///
    /// A recorded root inside it is readable: mounting is how an operator
    /// says "serve the repositories under here", and a server that mounted a
    /// repository's graph but refused to read its files would answer half of
    /// every question. A *second* granted directory, not a widening of the
    /// rule — a plane pointing outside both is still refused.
    pub granted: Option<&'a std::path::Path>,
    /// Whether a plane's own `synced_root` may be read wherever it points.
    pub plane_roots: bool,
}

impl<'a> TreeAccess<'a> {
    /// Access as a local process has it: the attached tree plus any plane's.
    pub fn local(attached: Option<&'a std::path::Path>) -> Self {
        Self {
            attached,
            granted: None,
            plane_roots: true,
        }
    }

    /// Every directory a plane's *recorded* root may lie under for this
    /// process to read it.
    fn roots(&self) -> impl Iterator<Item = &std::path::Path> {
        self.attached.into_iter().chain(self.granted)
    }

    /// The tree `snippet` reads for a plane recording `recorded`, or `None`
    /// when this process may not read it (with why).
    fn plane_root(
        &self,
        recorded: Option<&std::path::Path>,
    ) -> Result<Option<std::path::PathBuf>, anyhow::Error> {
        let Some(recorded) = recorded else {
            return Ok(self.attached.map(std::path::Path::to_path_buf));
        };
        if self.plane_roots {
            return Ok(Some(recorded.to_path_buf()));
        }
        if self
            .roots()
            .any(|granted| dr_strange_core::instance::dir_within(granted, recorded))
        {
            return Ok(Some(recorded.to_path_buf()));
        }
        let reads: Vec<String> = self.roots().map(|r| r.display().to_string()).collect();
        match reads.is_empty() {
            false => anyhow::bail!(
                "this plane's `synced_root` ({}) is not inside any directory this \
                 server reads ({}); run `serve watch` on that tree, mount it from a \
                 `[server] mount_root` that contains it, or use the stdio server on \
                 your own machine",
                recorded.display(),
                reads.join(", ")
            ),
            true => anyhow::bail!(
                "this server has no source tree attached and reads no local files — \
                 the plane's `synced_root` ({}) is readable only from `serve watch` \
                 on that tree or the stdio server",
                recorded.display()
            ),
        }
    }
}

/// Whether a cypher statement carries a `DELETE` or `REMOVE` clause — the
/// two that destroy, and so want the confirmation `drop_plane` wants.
///
/// A keyword scan over the text rather than the compiled statement, whose
/// ops are private to the parser. String literals and backtick names are
/// skipped so a value that says "delete" is not a clause, and a word after
/// `.` is a property, not a keyword. The scan errs toward asking: a stray
/// `remove` outside a literal costs one confirmed retry, while a missed one
/// would cost data.
///
/// The skipping mirrors the parser's lexing exactly, because any gap between
/// the two is a place to hide a clause: a string literal honours `\` escapes
/// (`'it\'s'`), while a backtick name has none and ends at the next backtick
/// unconditionally — treating `\` as an escape there would let `` `n\` ``
/// swallow the closing backtick and everything after it.
fn destroys(query: &str) -> bool {
    let mut word = String::new();
    let mut after_dot = false;
    let mut quote: Option<char> = None;
    let mut chars = query.chars().peekable();
    let is_keyword = |w: &str| w.eq_ignore_ascii_case("delete") || w.eq_ignore_ascii_case("remove");
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' && q != '`' {
                chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            if !after_dot && is_keyword(&word) {
                return true;
            }
            word.clear();
        }
        after_dot = c == '.';
        if matches!(c, '"' | '\'' | '`') {
            quote = Some(c);
        }
    }
    !after_dot && is_keyword(&word)
}

/// The file `file` names under `root`, or an error when it would land outside.
///
/// Every file the tools read goes through here: `file` is a tool argument or
/// a node property — `..`, an absolute path, or a symlink planted in the tree
/// are all ways of naming a file the tree does not hold. Rejected by shape
/// first (absolute, `..`, a drive prefix) so the message can say why, then by
/// where the resolved path lands, which is what catches a symlink.
fn contained(root: &std::path::Path, file: &str) -> AnyResult<std::path::PathBuf> {
    use std::path::Component;
    let rel = std::path::Path::new(file);
    let escapes = rel
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir));
    if rel.is_absolute() || escapes {
        anyhow::bail!(
            "refusing to read {file}: paths are relative to the source tree and \
             may not leave it"
        );
    }
    let root = root
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("reading {file}: source tree {}: {e}", root.display()))?;
    let full = root
        .join(rel)
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("reading {file}: {e}"))?;
    if !full.starts_with(&root) {
        anyhow::bail!(
            "refusing to read {file}: it resolves to {} — outside the source tree",
            full.display()
        );
    }
    Ok(full)
}

fn parse_metric(s: Option<&str>) -> Metric {
    match s.map(str::to_ascii_lowercase).as_deref() {
        Some("dot") => Metric::Dot,
        Some("l2") => Metric::L2,
        _ => Metric::Cosine,
    }
}

fn parse_dir(s: Option<&str>) -> Dir {
    match s.map(str::to_ascii_lowercase).as_deref() {
        Some("in") => Dir::In,
        Some("both") => Dir::Both,
        _ => Dir::Out,
    }
}

fn ok(value: Value) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(value.to_string())])
}

fn tool_error(msg: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(msg.into())])
}

impl DrStrange {
    /// Runs sync database work off the async runtime. A core error becomes a
    /// *tool-level* error (the caller sees the message); only a task-join
    /// failure is a protocol error (arch/06: rmcp's two failure modes).
    /// [`Self::blocking`] at the transport boundary: rmcp's `#[tool_router]`
    /// accepts only its own error type from a tool body, so this is the one
    /// place the crate's [`McpError`] becomes a wire error.
    async fn run<F>(&self, tool: &'static str, f: F) -> Result<CallToolResult, rmcp::ErrorData>
    where
        F: FnOnce(&Database) -> AnyResult<Value> + Send + 'static,
    {
        self.blocking(tool, f).await.map_err(Into::into)
    }

    /// Run a tool body against the database holding the plane its request
    /// names (issue #44): this process's own, or one it mounts.
    ///
    /// The resolution happens on the blocking thread, with the rest of the
    /// tool's work — it reads an index per mount, which is not something to
    /// do on the executor. A plane nothing serves fails exactly as it did
    /// before this existed, with the same message `Database::plane` gives.
    async fn run_in<T, F>(
        &self,
        tool: &'static str,
        req: T,
        f: F,
    ) -> Result<CallToolResult, rmcp::ErrorData>
    where
        T: Planed + Send + 'static,
        F: FnOnce(&Database, T) -> AnyResult<Value> + Send + 'static,
    {
        let instance = self.instance.clone();
        self.run(tool, move |host| {
            let mut req = req;
            let Some(instance) = instance else {
                return f(host, req);
            };
            let Some(asked) = req.plane().map(str::to_string) else {
                return f(host, req);
            };
            let at = instance.serving(&asked)?;
            // Under a prefix the plane is `far/x` here and `x` in the
            // database that holds it, which is the name to ask it for.
            req.set_plane(at.plane.clone());
            f(&at.db, req)
        })
        .await
    }

    async fn blocking<F>(&self, tool: &'static str, f: F) -> Result<CallToolResult, McpError>
    where
        F: FnOnce(&Database) -> AnyResult<Value> + Send + 'static,
    {
        // Held for the tool's whole body: this is the only thing bounding tool
        // work, since the transport releases its own permit once the call is
        // merely queued (see `with_tool_gate`). Queues rather than rejects — a
        // busy server should make an agent wait, not fail it — but not for
        // ever: past the deadline the wait is a tool error the agent can act
        // on, where an open-ended queue looks like a server that hung.
        let started = std::time::Instant::now();
        let closed =
            |_| McpError::Protocol(rmcp::ErrorData::internal_error("tool gate closed", None));
        let acquire = self.tools.clone().acquire_owned();
        let permit = match self.deadline {
            Some(limit) => match tokio::time::timeout(limit, acquire).await {
                Ok(permit) => permit.map_err(closed)?,
                Err(_) => {
                    tracing::warn!(tool, ?limit, "mcp tool waited past its deadline");
                    return Ok(tool_error(format!(
                        "{tool}: the server is busy — no tool slot freed within \
                         {}s; retry in a moment, or narrow the calls in flight",
                        limit.as_secs()
                    )));
                }
            },
            None => acquire.await.map_err(closed)?,
        };
        let db = self.db.clone();
        // The permit travels with the body, not with this future: a body that
        // outlives its deadline keeps its slot until it returns, so the gate
        // still counts the work that is actually running.
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f(&db)
        });
        let joined = match self.deadline {
            Some(limit) => {
                let left = limit.saturating_sub(started.elapsed());
                match tokio::time::timeout(left, task).await {
                    Ok(joined) => joined,
                    Err(_) => {
                        tracing::warn!(tool, ?limit, "mcp tool ran past its deadline");
                        return Ok(tool_error(format!(
                            "{tool}: did not finish within {}s; it keeps running \
                             to completion but this call is abandoned — narrow \
                             the request (a smaller `limit`, `depth` or \
                             document), or raise {ENV_TOOL_DEADLINE_SECS}",
                            limit.as_secs()
                        )));
                    }
                }
            }
            None => task.await,
        };
        let joined = joined
            .map_err(|e| rmcp::ErrorData::internal_error(format!("task join failed: {e}"), None))?;
        Ok(match joined {
            Ok(value) => {
                tracing::debug!(tool, "mcp tool ok");
                ok(value)
            }
            Err(e) => {
                tracing::warn!(tool, error = format!("{e:#}"), "mcp tool failed");
                // The whole chain, not the outermost context: "embedding the
                // query" without "DASHSCOPE_API_KEY is not set" behind it
                // tells an agent nothing it can act on.
                tool_error(format!("{e:#}"))
            }
        })
    }
}

// ---- tool logic ----------------------------------------------------------
//
// The database work of each tool lives in a plain `fn (&Database, req) ->
// Value`, so it's unit-testable without the async/rmcp machinery. The `#[tool]`
// methods below are one-line wrappers that run these on a blocking task.

fn scored_rows(rows: &[(dr_strange_core::NodeRecord, Option<f32>)]) -> Value {
    Value::Array(
        rows.iter()
            .map(|(n, s)| {
                let mut obj = json::node_to_json_lean(n);
                if let (Some(score), Value::Object(map)) = (s, &mut obj) {
                    map.insert("score".into(), jval!(score));
                }
                obj
            })
            .collect(),
    )
}

/// `list_planes`' body. `watched` is the tree this server has attached (the
/// `serve watch` directory or `[server] source_root`), which is what `grep`
/// reads; `snippet` reads any plane's own `synced_root`.
fn list_planes_logic(
    db: &Database,
    instance: Option<&dr_strange_core::Instance>,
    watched: Option<&std::path::Path>,
) -> AnyResult<Value> {
    // Every plane this *instance* serves, so a mounted repository's planes
    // are listed beside this database's own (issue #44) — this is the call an
    // agent makes to learn which repositories one server can answer for.
    let served: Vec<(String, Option<String>)> = match instance {
        Some(inst) => inst
            .planes()?
            .into_iter()
            .map(|s| (s.plane, s.mount))
            .collect(),
        None => db
            .planes()?
            .into_iter()
            .map(|(_, name)| (name, None))
            .collect(),
    };
    let names: Vec<String> = served.iter().map(|(n, _)| n.clone()).collect();
    let watched = watched.map(|w| w.canonicalize().unwrap_or_else(|_| w.to_path_buf()));
    let mut out = Vec::new();
    for (name, mount) in &served {
        let name = name.clone();
        let held = match instance {
            Some(inst) => Some(inst.serving(&name)?),
            None => None,
        };
        let (holder, within) = match &held {
            Some(at) => (at.db.as_ref(), at.plane.as_str()),
            None => (db, name.as_str()),
        };
        let plane = holder.plane(within)?;
        let cat = plane.catalog()?;
        let props = plane.properties()?;
        let mut row = jval!({
            "id": plane.id().0, "name": name, "mount": mount,
            "nodes": cat.node_count, "edges": cat.edge_count,
            "properties": json::properties_to_json(&props),
        });
        // Whether the source behind this plane can be read from here — the
        // fact that decides between `snippet`/`grep` and a shell command, so
        // it is stated per plane rather than left to be tried.
        if let Some(dr_strange_core::PropValue::Str(root)) =
            props.get("synced_root").map(|d| &d.value)
        {
            let dir = std::path::Path::new(root);
            let tree = if !dir.is_dir() {
                "not readable from this server — the directory is absent here; \
                 `context`/`describe` still answer from the graph"
            } else if watched.as_deref()
                == Some(
                    dir.canonicalize()
                        .unwrap_or_else(|_| dir.to_path_buf())
                        .as_path(),
                )
            {
                "attached — `grep` searches it and `snippet` reads it"
            } else {
                "readable — `snippet` reads it; `grep` searches only the tree this server watches"
            };
            if let Some(obj) = row.as_object_mut() {
                obj.insert("source_tree".into(), Value::String(tree.into()));
            }
        }
        // Which plane holds what, said rather than left to be inferred from a
        // name. The pairing is not a guess: a digest of a git checkout writes
        // the history beside the code plane under exactly this name, so both
        // ends of it are the host's own doing.
        let suffix = dr_strange_core::compact::HISTORY_SUFFIX;
        let kind = match name.as_str().strip_suffix(suffix) {
            Some(code) if names.iter().any(|n| n == code) => Some(format!(
                "the commit history of plane `{code}` — commits, branches, \
                 tags, merges and rebases; the `history` tool reads it"
            )),
            _ if names.iter().any(|n| *n == format!("{name}{suffix}")) => Some(format!(
                "source code; this repository's history is in plane \
                 `{name}{suffix}`"
            )),
            _ => None,
        };
        if let (Some(kind), Some(obj)) = (kind, row.as_object_mut()) {
            obj.insert("holds".into(), Value::String(kind));
        }
        out.push(row);
    }
    Ok(Value::Array(out))
}

fn describe_plane_logic(db: &Database, req: PlaneOnly) -> AnyResult<Value> {
    Ok(serde_json::to_value(db.plane(&req.plane)?.catalog()?)?)
}

/// The compact agent verbs' shared request: a fuzzy name and a plane.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct SymbolReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// Symbol name: an exact key, a `::name`/`.name` suffix, or a substring.
    name: String,
}

/// `grep`'s request: text over the attached source tree.
#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct GrepReq {
    /// What to find. Literal text unless `regex` is set — then Rust regex
    /// syntax, so `foo|bar`, `^pub fn \w+`, `set_\w+\(` all work.
    pub pattern: String,
    /// Treat `pattern` as a regular expression (default false).
    #[serde(default)]
    pub regex: Option<bool>,
    /// Case-insensitive matching (default false).
    #[serde(default)]
    pub ignore_case: Option<bool>,
    /// Only files under this directory or at this file (`crates/dr-strange-web`,
    /// `src/lib.rs`), or with this extension when it starts with a dot (`.rs`).
    /// Relative to the tree's root.
    #[serde(default)]
    pub path: Option<String>,
    /// Lines of surrounding source to show before and after each hit (default
    /// 0, capped at 10). Context lines carry `-` after the line number where
    /// hits carry `:`, as `rg -C` prints them.
    #[serde(default)]
    pub context: Option<usize>,
    /// Max matching lines returned (default 50, capped at 200).
    #[serde(default)]
    pub max_results: Option<usize>,
    /// Search what `.gitignore` excludes as well — build output, vendored
    /// trees, generated bundles (default false). The graph is built from the
    /// files the ignore rules admit, so by default this searches the same set:
    /// a hit in a generated file is not a hit in the source it came from.
    #[serde(default)]
    pub all_files: Option<bool>,
    /// The plane whose symbols the hits are placed in — each hit names the
    /// symbol it falls inside, the key `context`/`snippet` take next. Unset,
    /// the plane parsed from this tree (its `synced_root`) is used.
    #[serde(default)]
    pub plane: Option<String>,
}

/// `trace`'s request: two symbols, fuzzy like everywhere else.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct TraceReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// Where the flow starts.
    from: String,
    /// What it should reach.
    to: String,
}

/// The scope a tool asked for, named rather than numbered — `None` is this
/// plane alone, and an unknown word is refused instead of being read as one
/// of the two.
fn across_scope(asked: Option<&str>) -> AnyResult<Option<dr_strange_core::compact::Scope>> {
    use dr_strange_core::compact::Scope;
    match asked.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) if s.eq_ignore_ascii_case("attached") => Ok(Some(Scope::Attached)),
        Some(s) if s.eq_ignore_ascii_case("all") => Ok(Some(Scope::All)),
        Some(other) => Err(anyhow::anyhow!(
            "`across` is `attached` or `all`, not '{other}'"
        )),
    }
}

/// `impact`'s request: one symbol, how far to look, and across which graphs.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ImpactReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// The symbol whose radius to measure (fuzzy: an exact key, a
    /// `::name`/`.name` suffix, or a substring).
    name: String,
    /// Hops of incoming structural edges to walk (default 3, max 6).
    #[serde(default)]
    depth: Option<usize>,
    /// Also answer in other graphs: `attached` — the planes this one
    /// attaches — or `all`, every plane this instance holds. Omitted, the
    /// answer is this plane alone.
    #[serde(default)]
    across: Option<String>,
    /// Render the answer as Markdown instead, and return nothing at all
    /// where there is nothing to report. For pasting somewhere a person
    /// reads it — a pull request, an issue — never for reading here: the
    /// compact form says the same thing in fewer tokens.
    #[serde(default)]
    report: bool,
}

/// `mount`'s request: the database directory, and a prefix for its planes.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct MountReq {
    /// The database directory to open and serve.
    path: String,
    /// Serve this mount's planes as `<as>/<plane>`, for a repository whose
    /// plane name is already taken here.
    #[serde(rename = "as", default)]
    as_prefix: Option<String>,
}

/// `unmount`'s request: the name the mount is known by.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct UnmountReq {
    /// The mount to stop serving, by the name it was mounted under.
    name: String,
}

/// `wire`'s request: a path or a symbol, and optionally one verb.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct WireReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// A path (`/bridge/check`), a handler, or the function making a call.
    name: String,
    /// Narrow a path to one method — `GET`, `post`. A side that states no
    /// verb still answers, because it matches every one.
    #[serde(default)]
    verb: Option<String>,
    /// Render the answer as Markdown instead, and return nothing at all
    /// where there is nothing to report. For pasting somewhere a person
    /// reads it — a pull request, an issue — never for reading here: the
    /// compact form says the same thing in fewer tokens.
    #[serde(default)]
    report: bool,
}

/// `attach`'s request: a plane to reach, and where it is.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct AttachReq {
    /// The plane the attachment is recorded on.
    #[serde(default = "default_plane")]
    plane: String,
    /// The name to know it by, and the plane it names there unless `as` says
    /// otherwise.
    name: String,
    /// Where the other drsg is served (`http://host:port`). Omit for a plane
    /// on this instance.
    #[serde(default)]
    url: Option<String>,
    /// What the plane is called on the far side, when it is not `name`.
    #[serde(rename = "as", default)]
    as_plane: Option<String>,
    /// Also record the way back, so either plane can ask the other. Only for
    /// a plane on this instance.
    #[serde(default)]
    both: bool,
}

/// `detach`'s request: the name an attachment was made under.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct DetachReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// The name it was attached under.
    name: String,
}

/// `attachments`' request: one plane.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct AttachmentsReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// Ask each attachment served elsewhere whether it answers now, rather
    /// than listing it as recorded.
    #[serde(default)]
    probe: bool,
}

/// `fathom`'s request: one symbol and how wide a region around it.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct FathomReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// The symbol at the centre of the region (fuzzy, as `context` takes it).
    name: String,
    /// Hops to walk, out and in (default 2, max 6).
    #[serde(default)]
    depth: Option<usize>,
}

/// `history`'s request: which repository, what of it, and how much.
#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct HistoryReq {
    /// The history plane, or the code plane beside it — naming `myrepo` finds
    /// `myrepo_git`, because the first is what a reader has in mind.
    #[serde(default = "default_plane")]
    pub plane: String,
    /// A symbol (fuzzy, as `context` takes it) or a repository-relative path:
    /// the answer is the commits that changed the file it lives in, newest
    /// first, instead of the repository at a glance.
    #[serde(default)]
    pub name: Option<String>,
    /// Read declarations at each listed commit and at that commit's first
    /// parent: with a symbol, whether the commit moved it or only the file
    /// around it; with a path, which of the file's declarations moved.
    /// Costs two parses of one file per commit and needs the checkout the
    /// plane was parsed from, so it is asked for rather than assumed.
    #[serde(default)]
    pub exact: Option<bool>,
    /// Commits to list, newest first (default 15).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `deployed`'s request: which repository, and what is being asked about.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct DeployedReq {
    /// The code plane, or the ops plane beside it — naming `myrepo` finds
    /// `myrepo_ops` and `myrepo_git`, because the first is what a reader has
    /// in mind.
    #[serde(default = "default_plane")]
    plane: String,
    /// A workload, container, resource, image or rollout (`deploy/…`) key, or
    /// a revision. Omitted, the answer is every image the ops plane holds.
    #[serde(default)]
    target: Option<String>,
    /// The ops plane, when it is not the one the convention names.
    #[serde(default)]
    ops: Option<String>,
    /// The history plane, when it is not the one the convention names.
    #[serde(default)]
    history: Option<String>,
}

/// `runs`'s request: which runs plane, and which tasks in it.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct RunsReq {
    /// The code plane, or the runs plane beside it — naming `myrepo` reads
    /// `myrepo_runs`.
    #[serde(default = "default_plane")]
    plane: String,
    /// Only tasks whose text or key contains this.
    #[serde(default)]
    task: Option<String>,
    /// Only the runs of this declared name (`/run/<name>`), or of every
    /// declared name it begins.
    #[serde(default)]
    session: Option<String>,
    /// Only the runs this selector keeps, written as a side of `compare` is.
    #[serde(default)]
    select: Option<String>,
    /// At most this many tasks, or declared names with `summary`; 50 unless given.
    #[serde(default)]
    limit: Option<usize>,
    /// One line per declared name instead of every run.
    #[serde(default)]
    summary: bool,
    /// No message text: task keys and sizes only.
    #[serde(default)]
    no_text: bool,
}

/// What `runs` lists through MCP unless asked for more.
const RUNS_LIMIT: usize = 50;

/// `diff`'s request: which runs plane, and the two executions.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct DiffReq {
    /// The code plane, or the runs plane beside it — naming `myrepo` reads
    /// `myrepo_runs`.
    #[serde(default = "default_plane")]
    plane: String,
    /// Side A: a declared name, or a prefix of several.
    a: String,
    /// Side B, written as `a` is.
    b: String,
    /// List the tasks only one side asked, not just count them.
    #[serde(default)]
    unmatched: bool,
    /// No message text: task keys and run keys only.
    #[serde(default)]
    no_text: bool,
}

/// `show`'s request: which runs plane, which run, and optionally one message.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ShowReq {
    /// The code plane, or the runs plane beside it — naming `myrepo` reads
    /// `myrepo_runs`.
    #[serde(default = "default_plane")]
    plane: String,
    /// A run key from `runs`.
    run: String,
    /// Only message `n`, counted from 1 as `diverge` counts them.
    #[serde(default)]
    step: Option<usize>,
}

/// `compare`'s request: which runs plane, the two sides, and optionally a task.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct CompareReq {
    /// The code plane, or the runs plane beside it — naming `myrepo` reads
    /// `myrepo_runs`.
    #[serde(default = "default_plane")]
    plane: String,
    /// Side A: `key=value` filters over run properties joined by `,`
    /// (`model=…`, `session=…`, `source=…`), with `since=`/`until=` bounding
    /// the start time; empty selects every run.
    #[serde(default)]
    a: String,
    /// Side B, written as `a` is.
    #[serde(default)]
    vs: String,
    /// Only the runs of this task: a key from `runs`, or text the task contains.
    #[serde(default)]
    task: Option<String>,
}

/// `diverge`'s request: which runs plane, and which task in it.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct DivergeReq {
    /// The code plane, or the runs plane beside it — naming `myrepo` reads
    /// `myrepo_runs`.
    #[serde(default = "default_plane")]
    plane: String,
    /// A task key from `runs`, or text the task contains.
    task: String,
    /// Characters of each block shown; 80 unless given.
    #[serde(default)]
    chars: Option<usize>,
    /// Each block whole.
    #[serde(default)]
    full: bool,
    /// No message text: roles, block kinds, sizes and node keys only.
    #[serde(default)]
    no_text: bool,
}

/// `forget`'s request: which runs plane, which runs, and whether to delete.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ForgetReq {
    /// The code plane, or the runs plane beside it — naming `myrepo` reads
    /// `myrepo_runs`.
    #[serde(default = "default_plane")]
    plane: String,
    /// The runs, by the name `runs` lists or by key.
    runs: Vec<String>,
    /// Delete them; without it, only report what would go.
    #[serde(default)]
    apply: bool,
}

/// `stamp`'s request: which runs, which commit, and whether to write it.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct StampReq {
    /// The code plane, or the runs plane beside it — naming `myrepo` reads
    /// `myrepo_runs`.
    #[serde(default = "default_plane")]
    plane: String,
    /// The runs, by the name `runs` lists, by key, `tree:<prefix>` for every
    /// run made on that working tree, or `prefix:<name>` for every run whose
    /// name starts with it.
    runs: Vec<String>,
    /// The commit: a sha, or a branch, tag or `HEAD~n` the repository's
    /// history plane resolves.
    #[serde(default)]
    rev: Option<String>,
    /// Parameter values for the runs' answers, each `path=value`
    /// (`thinking.type=disabled`), the value read as JSON where it is JSON.
    #[serde(default)]
    params: Vec<String>,
    /// Write the stamp; without it, only report what would be stamped.
    #[serde(default)]
    apply: bool,
}

/// `snippet`'s request: one symbol's source.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SnippetReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    pub plane: String,
    /// A symbol (fuzzy: an exact key, a `::name`/`.name` suffix, or a
    /// substring) — or a file range, `path:line` / `path:start-end`, relative
    /// to the tree's root, for the lines around a `grep` hit or the rest of a
    /// long body.
    pub name: String,
    /// Lines of source returned from the declaration down (default 40,
    /// capped at 400). The answer says how to read on when it stops short.
    #[serde(default)]
    pub lines: Option<usize>,
}

/// `search`'s request: free text and a plane.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct SearchReq {
    /// Plane to operate in. Defaults to `startup`, which is empty on a
    /// normal install — pass the plane whose `synced_root` is this
    /// directory, as `list_planes` reports it.
    #[serde(default = "default_plane")]
    plane: String,
    /// What to look for, in plain words — no identifier needed.
    query: String,
    /// How many hits (default 8).
    #[serde(default)]
    k: Option<u64>,
}

/// Bounded literal search under `root`: build dirs and binaries skipped,
/// results and line lengths capped, paths relative to the root.
/// How `grep` matches a line: the literal text, or a compiled regex.
enum Matcher {
    Literal { needle: String, fold: bool },
    Regex(regex::Regex),
}

impl Matcher {
    fn new(req: &GrepReq) -> anyhow::Result<Self> {
        if req.pattern.trim().is_empty() {
            anyhow::bail!("an empty pattern matches everything and helps no one");
        }
        let fold = req.ignore_case.unwrap_or(false);
        if req.regex.unwrap_or(false) {
            let re = regex::RegexBuilder::new(&req.pattern)
                .case_insensitive(fold)
                .build()
                .map_err(|e| anyhow::anyhow!("`{}` is not a valid regex: {e}", req.pattern))?;
            return Ok(Self::Regex(re));
        }
        Ok(Self::Literal {
            needle: if fold {
                req.pattern.to_lowercase()
            } else {
                req.pattern.clone()
            },
            fold,
        })
    }

    fn is_match(&self, line: &str) -> bool {
        match self {
            Self::Regex(re) => re.is_match(line),
            Self::Literal { needle, fold: true } => line.to_lowercase().contains(needle.as_str()),
            Self::Literal {
                needle,
                fold: false,
            } => line.contains(needle.as_str()),
        }
    }
}

/// `grep`'s `path`: a directory or file under the root, or an extension when
/// it starts with a dot. `rel` is root-relative with `/` separators.
fn path_admits(filter: Option<&str>, rel: &str) -> bool {
    match filter.map(|f| f.trim_matches('/')) {
        None | Some("") => true,
        Some(ext) if ext.starts_with('.') && !ext.contains('/') => rel.ends_with(ext),
        Some(prefix) => rel == prefix || rel.starts_with(&format!("{prefix}/")),
    }
}

/// Whether a directory at `rel` can hold anything `path_admits` — so a scoped
/// grep walks only the branch it was pointed at.
fn dir_worth_entering(filter: Option<&str>, rel: &str) -> bool {
    match filter.map(|f| f.trim_matches('/')) {
        None | Some("") => true,
        Some(ext) if ext.starts_with('.') && !ext.contains('/') => true,
        Some(prefix) => {
            rel == prefix
                || rel.starts_with(&format!("{prefix}/"))
                || prefix.starts_with(&format!("{rel}/"))
        }
    }
}

/// Where a line sits in the graph: `file → [(line, key)]`, sorted by line,
/// from every node of the plane that records a `file` and a `line`. Built once
/// per `grep` from the plane the tree was parsed into, so each hit can name
/// the symbol it falls in — the key `context`/`snippet` take next, which is
/// what turns a text hit into a graph question instead of a `sed`.
struct SymbolIndex {
    by_file: ahash::AHashMap<String, Vec<(usize, String)>>,
}

impl SymbolIndex {
    fn from_plane(plane: &dr_strange_core::PlaneHandle<'_>) -> anyhow::Result<Self> {
        let mut by_file: ahash::AHashMap<String, Vec<(usize, String)>> = ahash::AHashMap::new();
        for n in plane.query().scan_all().nodes()? {
            let Some(key) = n.external_key.as_deref() else {
                continue;
            };
            let file = match n.properties.get("file").map(|d| &d.value) {
                Some(dr_strange_core::PropValue::Str(f)) => f.clone(),
                _ => continue,
            };
            let line = match n.properties.get("line").map(|d| &d.value) {
                Some(dr_strange_core::PropValue::Int(l)) if *l > 0 => *l as usize,
                _ => continue,
            };
            by_file
                .entry(file)
                .or_default()
                .push((line, key.to_string()));
        }
        for lines in by_file.values_mut() {
            lines.sort();
        }
        Ok(Self { by_file })
    }

    /// The symbol declared closest above `line` in `file`. A declaration's
    /// extent is not recorded, so a line past a short symbol's end still
    /// names that symbol — near enough to be the next call, and said as
    /// "in", not "is".
    fn enclosing(&self, file: &str, line: usize) -> Option<&str> {
        let declared = self.by_file.get(file)?;
        let after = declared.partition_point(|(l, _)| *l <= line);
        after.checked_sub(1).map(|i| declared[i].1.as_str())
    }
}

/// The plane whose facts were parsed from `root` — the one whose
/// `synced_root` is this directory — if any plane records that.
fn plane_for_root<'a>(
    db: &'a Database,
    root: &std::path::Path,
) -> anyhow::Result<Option<dr_strange_core::PlaneHandle<'a>>> {
    let wanted = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    for (_, name) in db.planes()? {
        let plane = db.plane(&name)?;
        let recorded = match plane.properties()?.get("synced_root").map(|d| &d.value) {
            Some(dr_strange_core::PropValue::Str(r)) => std::path::PathBuf::from(r),
            _ => continue,
        };
        if recorded.canonicalize().unwrap_or(recorded) == wanted {
            return Ok(Some(plane));
        }
    }
    Ok(None)
}

/// Directories no text search of a source tree wants, ignore files or not: a
/// build output, a dependency cache, another tool's store.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    ".codegraph",
    ".codebase-memory",
];

fn grep_tree(
    root: &std::path::Path,
    req: &GrepReq,
    symbols: Option<&SymbolIndex>,
) -> anyhow::Result<String> {
    const MAX_FILE: u64 = 2 * 1024 * 1024;
    let matcher = Matcher::new(req)?;
    let filter = req.path.as_deref();
    let mut g = GrepOut {
        out: String::new(),
        hits: 0,
        cap: req.max_results.unwrap_or(50).clamp(1, 200),
        around: req.context.unwrap_or(0).min(10),
        capped: false,
        named_any: false,
        symbols,
    };

    // The walk starts from the tree's real path so every entry under it can be
    // judged against it — a symlink that leaves the tree is a file the tree
    // does not hold, and is passed over as one it cannot read would be.
    let root = &root
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("source tree {}: {e}", root.display()))?;
    for entry in walker(root, req, filter).build() {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .display()
            .to_string();
        if !path_admits(filter, &rel) || meta.len() > MAX_FILE {
            continue;
        }
        // The walk does not follow links, so a linked directory is never
        // entered and `metadata` here described the link itself; a linked file
        // is read only where it lands inside the tree.
        if meta.file_type().is_symlink() {
            let Ok(target) = contained(root, &rel) else {
                continue;
            };
            // The link's own metadata described the link; size and kind are
            // the target's.
            let readable = std::fs::metadata(&target)
                .map(|m| m.is_file() && m.len() <= MAX_FILE)
                .unwrap_or(false);
            if !readable {
                continue;
            }
        }
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if bytes[..bytes.len().min(4096)].contains(&0) {
            continue; // binary
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        g.file(&rel, &lines, &matcher);
        if g.capped {
            break;
        }
    }
    Ok(g.finish(req))
}

/// `grep`'s walk over the attached tree, in the tree's own sorted order.
///
/// Ignore files are a project's own statement of what is derived rather than
/// source, and the digest already reads them — so unless `all_files` is set
/// this walk reads the same ones, and the graph and the text search agree on
/// what the tree holds.
fn walker(root: &std::path::Path, req: &GrepReq, filter: Option<&str>) -> ignore::WalkBuilder {
    let honour_ignores = !req.all_files.unwrap_or(false);
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .git_ignore(honour_ignores)
        .git_global(honour_ignores)
        .git_exclude(honour_ignores)
        .parents(honour_ignores)
        .ignore(honour_ignores)
        // A tree an agent was pointed at need not be a checkout for its
        // `.gitignore` to mean what it says.
        .require_git(false)
        // A dotfile is source (`.gitignore`, `.rustfmt.toml`) and is searched;
        // a dot-*directory* is some tool's own store, pruned below with the
        // build directories.
        .hidden(false)
        .follow_links(false)
        .sort_by_file_name(std::ffi::OsStr::cmp);
    let (root, scope) = (root.to_path_buf(), filter.map(str::to_owned));
    builder.filter_entry(move |entry| {
        if !entry.file_type().is_some_and(|t| t.is_dir()) {
            return true;
        }
        // Depth 0 is the root itself: it is where the walk was pointed, so its
        // own name is not a reason to refuse it.
        if entry.depth() == 0 {
            return true;
        }
        let name = entry.file_name().to_string_lossy();
        if name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref()) {
            return false;
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .display()
            .to_string();
        dir_worth_entering(scope.as_deref(), &rel)
    });
    builder
}

/// The model half of a digest: build the providers, extract, and fold the
/// model's account into the parser's.
///
/// Provider keys come from the server's environment, never from tool
/// parameters — `key_env` names the variable, it does not carry the key.
#[allow(clippy::too_many_arguments)]
/// What one digest run needs beyond its input: where it came from, the id it
/// stamps, the mode it reads in, and the two providers it may call.
///
/// The providers arrive already checked by [`wire_provider`] — a name the
/// request supplied is a preset or the operator's own, never a base URL, and
/// the key variable is the one that provider reads.
struct DigestRun<'a> {
    source: String,
    run_id: String,
    mode: dr_strange_llm::DigestMode,
    chat: (&'a str, Option<&'a str>),
    embed: (&'a str, Option<&'a str>),
}

fn run_digest(
    facts: dr_strange_llm::Preprocessed,
    req: &Digest,
    tuning: &DigestTuning,
    p: &dr_strange_core::PlaneHandle<'_>,
    run: DigestRun<'_>,
) -> AnyResult<dr_strange_llm::DigestResult> {
    let DigestRun {
        source,
        run_id,
        mode,
        chat: (chat_provider, chat_key_env),
        embed: (embed_provider, embed_key_env),
    } = run;
    let embed = !req.no_embed;

    // Provider keys come from the server's environment (never tool params) —
    // `key_env` names the variable, it does not carry the key.
    let chat = dr_strange_llm::build_provider(
        chat_provider,
        req.model.as_deref(),
        None,
        chat_key_env,
        false,
    )?;
    let embedder = dr_strange_llm::build_provider(
        embed_provider,
        req.embed_model.as_deref(),
        None,
        embed_key_env,
        embed,
    )?;
    let opts = dr_strange_llm::DigestOptions {
        source,
        model: chat.model().to_string(),
        run_id,
        chunk_chars: tuning.chunk_chars,
        embed,
        concurrency: tuning.concurrency,
        mode,
        refine_max_entities: None,
        refine_max_context: None,
    };

    let cands = dr_strange_llm::PlaneCandidates::new(p);
    let plane_source = req
        .link
        .unwrap_or(true)
        .then_some(&cands as &dyn dr_strange_llm::CandidateSource);
    // Grounded whether or not `link` is on: without this the model is told the
    // facts this very run parsed are new, and proposes a duplicate of what the
    // parser just established.
    let grounded = dr_strange_llm::FactsAndPlane::new(&facts, plane_source);
    let extracted = dr_strange_llm::digest(&facts.prose, &chat, &embedder, Some(&grounded), &opts)?;
    Ok(dr_strange_llm::fold(facts, extracted))
}

/// What a digest is being asked to read, resolved before anything expensive:
/// a refused `path` should cost no provider call.
///
/// Returns the facts and the plugin builds that produced them — a text digest
/// loads no plugins and records none.
fn resolve_input(
    req: &Digest,
    local_files: bool,
) -> AnyResult<(dr_strange_llm::Preprocessed, Vec<dr_strange_llm::Manifest>)> {
    // Built only on the branch that routes: a text digest never needs the
    // plugin store, and must not fail because something in it is broken.
    let load_plugins = || -> AnyResult<dr_strange_llm::Plugins> {
        let mut options = std::collections::BTreeMap::new();
        if req.plugin_source.unwrap_or(false) {
            options.insert(
                "rust".to_string(),
                vec![("include_source".to_string(), "true".to_string())],
            );
        }
        dr_strange_llm::Plugins::load(&dr_strange_llm::PluginConfig {
            options,
            ..Default::default()
        })
    };
    let handler = req.handler.as_deref();
    let mut ran_plugins: Vec<dr_strange_llm::Manifest> = Vec::new();

    let facts = match &req.path {
        // Text sent over the wire stays prose, deliberately. Preprocessing is
        // for reading a checkout the agent already has — it is worth its cost
        // when a plugin can pull the files around the one it was handed, and
        // that pull is exactly what a shared server must not offer. Routing it
        // here would hand every caller a handler whose only reachable input is
        // the server's own filesystem.
        None => dr_strange_llm::Preprocessed::prose_only("text", req.text.clone()),
        Some(_) if !local_files => anyhow::bail!(
            "this server does not read local files — send the document as `text`. \
             (`path` is honoured only by the stdio server, which runs on your own machine.)"
        ),
        Some(path) => {
            let p = std::path::Path::new(path);
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.clone());
            // A directory is a legal source since ROADMAP §11: the preprocessor
            // pulls what it needs, so "digest this project" needs no file list.
            if p.is_dir() {
                let host = dr_strange_llm::LocalFiles::new(p)
                    .map_err(|e| anyhow::anyhow!("reading {path}: {e}"))?;
                let plugins = load_plugins()?;
                ran_plugins = plugins.manifests();
                dr_strange_llm::route_tree(&host, handler, &plugins)?
            } else {
                let bytes =
                    std::fs::read(path).map_err(|e| anyhow::anyhow!("reading {path}: {e}"))?;
                let host = dr_strange_llm::LocalFiles::new(
                    p.parent().unwrap_or(std::path::Path::new(".")),
                )
                .map_err(|e| anyhow::anyhow!("reading {path}: {e}"))?;
                let plugins = load_plugins()?;
                ran_plugins = plugins.manifests();
                dr_strange_llm::route_document(&name, &bytes, handler, &host, &plugins)
                    .map_err(|e| anyhow::anyhow!("reading {path}: {e}"))?
            }
        }
    };
    if facts.nodes.is_empty() && !facts.needs_model() {
        anyhow::bail!("nothing to digest — give `text`, or `path` on a stdio server");
    }
    Ok((facts, ran_plugins))
}

/// One `grep` run's accumulating output, and the bounds it reports hitting.
struct GrepOut<'a> {
    out: String,
    hits: usize,
    cap: usize,
    /// Lines of surrounding source per hit.
    around: usize,
    capped: bool,
    /// Whether any hit was placed in a symbol — the footer only earns its
    /// line if at least one was.
    named_any: bool,
    symbols: Option<&'a SymbolIndex>,
}

impl GrepOut<'_> {
    /// One file's matches, printed with their context.
    ///
    /// Hits are collected first and printed after, so the context around one
    /// hit never repeats a line another hit already showed.
    fn file(&mut self, rel: &str, lines: &[&str], matcher: &Matcher) {
        let mut matched: Vec<usize> = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if !matcher.is_match(line) {
                continue;
            }
            if self.hits == self.cap {
                self.capped = true;
                break;
            }
            matched.push(i);
            self.hits += 1;
        }
        let mut printed_through: Option<usize> = None; // last line index shown
        let mut last_symbol: Option<&str> = None;
        for &i in &matched {
            let start = i.saturating_sub(self.around);
            let end = (i + self.around).min(lines.len().saturating_sub(1));
            let from = match printed_through {
                Some(p) if p + 1 >= start => p + 1,
                Some(_) => {
                    // A gap between context groups, as `rg -C` marks it; plain
                    // hits are one line each and need no marker.
                    if self.around > 0 {
                        self.out.push_str("--\n");
                    }
                    start
                }
                None => start,
            };
            for (j, line) in lines.iter().enumerate().take(end + 1).skip(from) {
                let sep = if j == i { ':' } else { '-' };
                self.out
                    .push_str(&format!("{rel}:{}{sep} {}\n", j + 1, clip(line)));
                if j == i
                    && let Some(key) = self.symbols.and_then(|s| s.enclosing(rel, i + 1))
                    && last_symbol != Some(key)
                {
                    self.out.push_str(&format!("    in {key}\n"));
                    last_symbol = Some(key);
                    self.named_any = true;
                }
            }
            printed_through = Some(end.max(printed_through.unwrap_or(0)));
        }
    }

    /// The honesty footer: what was not searched, what was cut, and the call
    /// to make next.
    fn finish(mut self, req: &GrepReq) -> String {
        if self.hits == 0 {
            self.out.push_str("no matches\n");
            if let Some(f) = req.path.as_deref() {
                self.out
                    .push_str(&format!("(searched only `{f}`; drop `path` to widen)\n"));
            }
            // What was not searched has to be said where the absence is read,
            // or an ignored file reads as a file that does not exist.
            if !req.all_files.unwrap_or(false) {
                self.out.push_str(
                    "(ignored files were not searched — build output, vendored trees; \
                     `all_files: true` includes them)\n",
                );
            }
            // A regex-shaped pattern sent to a literal search fails exactly like a
            // real absence: both say "no matches". That silence is what turns a
            // mistyped pattern into "I checked, it isn't there" in someone's
            // conclusion. Only when `regex` was not asked for — having asked, an
            // empty result means what it says.
            if !req.regex.unwrap_or(false)
                && let Some(tell) = regex_tell(&req.pattern)
            {
                self.out.push_str(&format!(
                    "note: search text contains a regexp pattern ({tell}). it seems to be a pattern match \
                     but `regex` flag argument set to false. you can retry this search with `regex` flag set to true.\n"
                ));
            }
        } else if self.capped {
            let cap = self.cap;
            self.out.push_str(&format!(
                "… capped at {cap} matches — narrow the pattern (or `path`) or raise max_results\n"
            ));
        }
        if self.named_any {
            self.out.push_str(
                "context <key> expands any symbol named above; snippet <key> shows its source\n",
            );
        }
        self.out
    }
}

/// The construct that gives a literal search pattern away as a regex, if any.
///
/// `(`, `[` and a lone `.` are deliberately absent: they are ordinary in a
/// literal code search (`TrimPrefix(`), and a hint that cries wolf is read past.
pub(crate) fn regex_tell(pattern: &str) -> Option<&'static str> {
    const REGEX_TELLS: &[&str] = &["|", ".*", ".+", r"\d", r"\w", r"\s", r"\b"];
    REGEX_TELLS.iter().copied().find(|t| pattern.contains(t))
}

/// One line as `grep` prints it: trimmed, and cut at a width past which a
/// minified or generated line says nothing more.
fn clip(line: &str) -> String {
    const MAX_LINE: usize = 300;
    let mut shown = line.trim_end();
    if shown.len() > MAX_LINE {
        let mut end = MAX_LINE;
        while !shown.is_char_boundary(end) {
            end -= 1;
        }
        shown = &shown[..end];
    }
    shown.to_string()
}

fn compact_logic(
    db: &Database,
    req: SymbolReq,
    render: fn(&dr_strange_core::PlaneHandle<'_>, &str) -> dr_strange_core::Result<String>,
) -> AnyResult<Value> {
    let plane = db.plane(&req.plane)?;
    Ok(Value::String(render(&plane, &req.name)?))
}

/// Commits whose declaration `exact` reads before it says it stopped.
///
/// Each costs two tree opens and two parses of one file, so a symbol in a
/// much-edited file would otherwise spend a minute of wasm on rows a reader
/// has not asked to see. Fifteen is the listing's own default length, which
/// makes the common call exact all the way down.
const EXACT_COMMITS: usize = 15;

/// Files one commit's row reads before the rest are counted unread.
///
/// A directory's commit can touch dozens, and a line that names declarations
/// in thirty files is not a line anyone reads. Eight is what still fits a
/// screen when each is named beneath the commit.
const EXACT_FILES: usize = 8;

/// Files the whole pass reads, however it spends them.
///
/// The per-commit cap bounds a line; this bounds the wait. Each file is read
/// at two revisions, so forty is eighty parses — the same order as the
/// single-symbol pass over its fifteen commits, which is the cost a reader
/// has already agreed to by asking for `exact`.
const EXACT_FILES_TOTAL: usize = 40;

/// `history`: a repository at a glance, the commits that changed one name,
/// or those commits with the declaration read at each.
///
/// `access` and `parsers` are consulted only by `exact`: a call that asks for
/// the listing alone must still answer where there is no tree to read.
pub fn history_logic(
    db: &Database,
    access: TreeAccess<'_>,
    parsers: &dyn recall::Parsers,
    req: HistoryReq,
) -> AnyResult<Value> {
    let (history, code) = dr_strange_core::touched::planes(db, &req.plane)?;
    let Some(name) = req.name.clone() else {
        return Ok(Value::String(dr_strange_core::compact::history(
            &history, req.limit,
        )?));
    };
    let asked = dr_strange_core::touched::Asked {
        history: &history,
        code: code.as_ref(),
        name: &name,
        limit: req.limit,
    };
    let found = dr_strange_core::touched::candidates(&asked)?;
    let marks = match (req.exact.unwrap_or(false), code.as_ref()) {
        (true, Some(code)) => exact_marks(
            ExactPass {
                history: &history,
                code,
                access,
                parsers,
                symbol: found.symbol(),
            },
            &found,
        )?,
        // The code plane is where the tree a declaration is read from is
        // recorded, so without it there is nothing to read at any revision.
        (true, None) => dr_strange_core::touched::Marks {
            note: Some(
                "`exact` reads declarations out of the tree the code plane beside this \
                 history records, and there is no such plane here"
                    .to_string(),
            ),
            ..Default::default()
        },
        (false, _) => Default::default(),
    };
    Ok(Value::String(found.stated(&asked, &marks)?))
}

/// What one `exact` pass reads from.
struct ExactPass<'a> {
    history: &'a dr_strange_core::PlaneHandle<'a>,
    code: &'a dr_strange_core::PlaneHandle<'a>,
    access: TreeAccess<'a>,
    parsers: &'a dyn recall::Parsers,
    /// The symbol asked about, or `None` when the name was a path and every
    /// declaration in the file is in scope.
    symbol: Option<&'a str>,
}

/// What a directory pass has spent of its budget, so the note can say.
#[derive(Default)]
struct Spent {
    /// Files read, at two revisions each.
    read: std::cell::Cell<usize>,
    /// Paths a cap kept it from opening at all.
    unread: std::cell::Cell<usize>,
}

/// What one commit was found to have done.
struct Verdict {
    /// The mark on the commit's own line.
    mark: String,
    /// Lines written beneath it, where the mark cannot hold the answer.
    under: Vec<String>,
    /// Whether the comparison reached an answer at all.
    settled: bool,
}

/// Each commit's verdict, from a reader that can compare one against its
/// parent.
///
/// Taken as a closure so the cap, the tally and the note are written once:
/// a symbol pass, a file pass and a directory pass differ in what they read,
/// not in how much of the listing they get through or how they report
/// stopping.
fn walk_commits(
    history: &dr_strange_core::PlaneHandle<'_>,
    rows: &[dr_strange_core::touched::Row],
    verdict: impl Fn(&dr_strange_core::touched::Row, Option<&str>) -> Verdict,
) -> (dr_strange_core::touched::Marks, usize) {
    let mut marks = dr_strange_core::touched::Marks::default();
    let mut unsettled = 0;
    for row in rows.iter().take(EXACT_COMMITS) {
        let parent = first_parent(history, &row.sha);
        let found = verdict(row, parent.as_deref());
        if !found.settled {
            unsettled += 1;
        }
        marks.per_commit.insert(row.short.clone(), found.mark);
        if !found.under.is_empty() {
            marks.detail.insert(row.short.clone(), found.under);
        }
    }
    (marks, unsettled)
}

/// Read the symbol's declaration at each listed commit and at its first
/// parent, as a mark per commit.
fn exact_marks(
    pass: ExactPass<'_>,
    found: &dr_strange_core::touched::Touched,
) -> AnyResult<dr_strange_core::touched::Marks> {
    let Some(root) = pass
        .access
        .plane_root(recorded_root(pass.code).as_deref())?
    else {
        return Ok(dr_strange_core::touched::Marks {
            note: Some(
                "`exact` needs the git checkout the plane was parsed from, and this process \
                 has none — the listing above is file-level"
                    .to_string(),
            ),
            ..Default::default()
        });
    };
    let rows = found.rows();
    let spent = Spent::default();
    let reader = recall::DirDeclarations::new(&root, pass.parsers);
    let (mut marks, unsettled) = match (pass.symbol, found.dir()) {
        (Some(symbol), _) => {
            let sym = recall::resolve_symbol(pass.code, "", symbol, "HEAD")?;
            let one = recall::Declarations::new(&root, pass.parsers, sym);
            walk_commits(pass.history, &rows, |row, older| {
                let verdict = one.moved(&row.sha, older);
                Verdict {
                    mark: verdict.mark(),
                    under: Vec::new(),
                    settled: verdict.settled(),
                }
            })
        }
        // A path: one parse of the file yields every declaration in it, so
        // this costs what the single-symbol pass costs and says more.
        (None, false) => {
            let path = found.path().to_string();
            walk_commits(pass.history, &rows, |row, older| {
                let verdict = reader.moved_one(&path, &row.sha, older);
                Verdict {
                    mark: verdict.mark(),
                    under: Vec::new(),
                    settled: verdict.settled(),
                }
            })
        }
        // A directory: the files one commit touched under it are read in one
        // parse per revision, so what the listing costs is a budget of files
        // rather than a multiple of the single-file pass.
        (None, true) => walk_commits(pass.history, &rows, |row, older| {
            let budget = EXACT_FILES_TOTAL.saturating_sub(spent.read.get());
            let take = budget.min(EXACT_FILES).min(row.paths.len());
            let (read, unread) = row.paths.split_at(take);
            spent.read.set(spent.read.get() + read.len());
            spent.unread.set(spent.unread.get() + unread.len());
            let mut tally = recall::Tally {
                unread: unread.len(),
                ..Default::default()
            };
            let mut under = Vec::new();
            for (path, moves) in reader.moved(read, &row.sha, older) {
                tally.with(&moves);
                under.push(format!("{path}  {}", moves.mark()));
            }
            for path in unread {
                under.push(format!("{path}  ? unread"));
            }
            Verdict {
                mark: tally.mark(),
                // A commit that read nothing says so on its own line; the
                // paths beneath it would be a list of what was not done.
                under: match read.is_empty() {
                    true => Vec::new(),
                    false => under,
                },
                settled: tally.settled(),
            }
        }),
    };
    let read = rows.len().min(EXACT_COMMITS);
    let mut note = format!("`exact` read {read} commit(s)");
    if found.dir() {
        note.push_str(&format!(
            " and {} file(s) beneath `{}`, each at the commit and at its first parent",
            spent.read.get(),
            found.path()
        ));
    }
    if rows.len() > EXACT_COMMITS {
        note.push_str(&format!(
            ", leaving {} older unread — narrow with `limit`",
            rows.len() - EXACT_COMMITS
        ));
    }
    if spent.unread.get() > 0 {
        note.push_str(&format!(
            "; {} path(s) marked `? unread` were never opened — the pass stops at \
             {EXACT_FILES_TOTAL} file(s) and {EXACT_FILES} per commit, so narrow with \
             `limit` or name a directory further down",
            spent.unread.get()
        ));
    }
    if unsettled > 0 {
        note.push_str(&format!(
            "; {unsettled} could not be settled and carry `?` with the reason, which is not \
             the same as unchanged"
        ));
    }
    marks.note = Some(note);
    Ok(marks)
}

/// The first parent of a commit, or `None` for a root.
///
/// First parent, not any parent: that is the line the commit was made on, so
/// a merge is compared against what it was merged into rather than against
/// the branch it absorbed.
fn first_parent(history: &dr_strange_core::PlaneHandle<'_>, sha: &str) -> Option<String> {
    match dr_strange_core::rev::resolve_rev(history, None, &format!("{sha}~1")) {
        Ok(dr_strange_core::rev::RevAnswer::One(commit)) => Some(commit.sha.as_str().to_string()),
        _ => None,
    }
}

/// `deployed`: the ops plane joined to the history plane beside it.
fn deployed_logic(db: &Database, req: DeployedReq) -> AnyResult<Value> {
    let (ops, history) = ops_planes(db, &req)?;
    Ok(Value::String(dr_strange_core::ops::deployed(
        &ops,
        history.as_ref(),
        req.target.as_deref(),
    )?))
}

/// `runs`: a runs plane, task by task, or summed up per declared name.
fn runs_logic(db: &Database, req: RunsReq) -> AnyResult<Value> {
    use dr_strange_replay::compare::Selector;
    use dr_strange_replay::runs::{Listing, runs};
    let named = dr_strange_replay::fold::RunsPlane::named(&req.plane);
    let select = req
        .select
        .as_deref()
        .map(|s| Selector::parse(s)?.resolved(db, &named))
        .transpose()?;
    let plane = named.open(db)?;
    let listing = Listing {
        task: req.task.as_deref(),
        session: req.session.as_deref(),
        select: select.as_ref(),
        limit: Some(req.limit.unwrap_or(RUNS_LIMIT)),
        summary: req.summary,
        withheld: req.no_text,
    };
    Ok(Value::String(runs(&plane, &listing)?))
}

/// `diverge`: where one task's runs split.
fn diverge_logic(db: &Database, req: DivergeReq) -> AnyResult<Value> {
    use dr_strange_replay::diverge::Quote;
    let plane = dr_strange_replay::fold::RunsPlane::named(&req.plane).open(db)?;
    let quote = match (req.chars, req.full, req.no_text) {
        (_, _, true) => Quote::Withheld,
        (_, true, _) => Quote::Whole,
        (Some(n), _, _) => Quote::Cut(n),
        _ => Quote::default(),
    };
    Ok(Value::String(dr_strange_replay::diverge::diverge(
        &plane, &req.task, quote,
    )?))
}

/// `diff`: two executions, task by task.
fn diff_logic(db: &Database, req: DiffReq) -> AnyResult<Value> {
    let plane = dr_strange_replay::fold::RunsPlane::named(&req.plane).open(db)?;
    let sides = dr_strange_replay::diff::Sides {
        a: &req.a,
        b: &req.b,
        unmatched: req.unmatched,
        withheld: req.no_text,
    };
    Ok(Value::String(dr_strange_replay::diff::diff(
        &plane, &sides,
    )?))
}

/// `show`: one run whole, or one of its messages.
fn show_logic(db: &Database, req: ShowReq) -> AnyResult<Value> {
    let plane = dr_strange_replay::fold::RunsPlane::named(&req.plane).open(db)?;
    Ok(Value::String(dr_strange_replay::show::show(
        &plane, &req.run, req.step,
    )?))
}

/// `forget`: runs removed, what other runs share kept.
fn forget_logic(db: &Database, req: ForgetReq) -> AnyResult<Value> {
    use dr_strange_replay::fold::{Mode, RunsPlane};
    let plane = RunsPlane::named(&req.plane);
    let mode = if req.apply {
        Mode::Apply
    } else {
        Mode::Preview
    };
    let forgotten = dr_strange_replay::forget::forget(db, &plane, &req.runs, mode)?;
    Ok(Value::String(forgotten.render(&plane)))
}

/// `stamp`: runs given a commit, or their answers parameter values, by hand.
fn stamp_logic(db: &Database, req: StampReq) -> AnyResult<Value> {
    use dr_strange_replay::fold::{Mode, RunsPlane};
    let plane = RunsPlane::named(&req.plane);
    let by_hand = dr_strange_replay::stamp::ByHand {
        rev: req
            .rev
            .as_deref()
            .map(|r| dr_strange_replay::rev::resolve(db, &plane, r))
            .transpose()?,
        runs: req.runs,
        params: req.params,
    };
    let mode = if req.apply {
        Mode::Apply
    } else {
        Mode::Preview
    };
    let stamped = dr_strange_replay::stamp::by_hand(db, &plane, &by_hand, mode)?;
    Ok(Value::String(stamped))
}

/// `compare`: two sets of runs against each other.
fn compare_logic(db: &Database, req: CompareReq) -> AnyResult<Value> {
    use dr_strange_replay::compare::{Selector, compare};
    let runs = dr_strange_replay::fold::RunsPlane::named(&req.plane);
    let plane = runs.open(db)?;
    let a = Selector::parse(&req.a)?.resolved(db, &runs)?;
    let b = Selector::parse(&req.vs)?.resolved(db, &runs)?;
    Ok(Value::String(compare(&plane, &a, &b, req.task.as_deref())?))
}

/// The planes this request names, resolved by core's own convention — the
/// same one the CLI arm reads, so the two cannot pair planes differently.
fn ops_planes<'db>(
    db: &'db Database,
    req: &DeployedReq,
) -> AnyResult<(
    dr_strange_core::PlaneHandle<'db>,
    Option<dr_strange_core::PlaneHandle<'db>>,
)> {
    Ok(dr_strange_core::ops::planes(
        db,
        &dr_strange_core::ops::Asked {
            plane: &req.plane,
            ops: req.ops.as_deref(),
            history: req.history.as_deref(),
        },
    )?)
}

fn get_node_logic(db: &Database, req: GetNode) -> AnyResult<Value> {
    let p = db.plane(&req.plane)?;
    let node = match (req.id, &req.key) {
        (Some(id), _) => p.node(NodeId(id))?,
        (None, Some(key)) => p.node_by_key(key)?,
        (None, None) => anyhow::bail!("provide `id` or `key`"),
    };
    Ok(node
        .map(|n| json::node_to_json_lean(&n))
        .unwrap_or(Value::Null))
}

pub fn traverse_logic(db: &Database, req: Traverse) -> AnyResult<Value> {
    let p = db.plane(&req.plane)?;
    let from = match (req.from_id, &req.from_key) {
        (Some(id), _) => NodeId(id),
        (None, Some(key)) => p
            .node_by_key(key)?
            .map(|n| n.id)
            .ok_or_else(|| anyhow::anyhow!("no node with key '{key}'"))?,
        (None, None) => anyhow::bail!("provide `from_id` or `from_key`"),
    };
    let dir = parse_dir(req.direction.as_deref());
    let (min, max) = (req.min.unwrap_or(1), req.max.unwrap_or(1));
    let ids = p
        .query()
        .seek_ids([from])
        .expand_var(dir, req.edge_type.as_deref(), min, max)
        .distinct()
        .ids()?;
    Ok(jval!(ids.iter().map(|i| i.0).collect::<Vec<_>>()))
}

fn query_logic(db: &Database, req: Query) -> AnyResult<Value> {
    let plan: LogicalPlan = serde_json::from_value(req.plan)?;
    read_result(db.plane(&req.plane)?.query_from_plan(plan))
}

/// Render what a read query returns: a table when its plan projects, its
/// nodes otherwise.
/// The commit a plane mirrors, when `digest` or `serve watch` stamped one.
/// Such a plane is reconciled against its source tree on every fold, which
/// is what makes it both the plane to answer in compact text and the plane
/// to refuse ad-hoc writes on.
fn mirrored_commit(plane: &PlaneHandle<'_>) -> AnyResult<Option<String>> {
    Ok(plane
        .properties()?
        .get("synced_commit")
        .and_then(|d| match &d.value {
            PropValue::Str(commit) => Some(commit.clone()),
            _ => None,
        }))
}

fn read_result(q: dr_strange_core::QueryBuilder<'_>) -> AnyResult<Value> {
    match q.plan().project.is_some() {
        true => Ok(json::table_to_json(&q.table()?)),
        false => Ok(scored_rows(&q.scored_nodes()?)),
    }
}

/// Default result cap for the whole-graph algorithms (they can produce a row
/// per node); shortest_path is unaffected.
const ALGO_LIMIT: usize = 100;

fn algo_logic(db: &Database, req: Algo) -> AnyResult<Value> {
    let plane = db.plane(&req.plane)?;
    let mut builder = plane.algo();
    if let Some(label) = &req.label {
        builder = builder.label(label.clone());
    }
    let limit = req.limit.unwrap_or(ALGO_LIMIT);

    match req.algo.as_str() {
        "pagerank" => {
            let d = PageRankOptions::default();
            let opts = PageRankOptions {
                damping: req.damping.unwrap_or(d.damping),
                max_iters: req.max_iters.unwrap_or(d.max_iters),
                tolerance: req.tolerance.unwrap_or(d.tolerance),
            };
            let scored = builder.pagerank(opts)?;
            let count = scored.len();
            let results: Vec<Value> = scored
                .into_iter()
                .take(limit)
                .map(|(id, s)| jval!({ "id": id.0, "score": s }))
                .collect();
            Ok(jval!({ "algo": "pagerank", "results": results, "count": count }))
        }
        "components" => {
            let (rows, count) = builder.connected_components()?;
            let results: Vec<Value> = rows
                .into_iter()
                .take(limit)
                .map(|(id, rep)| jval!({ "id": id.0, "component": rep.0 }))
                .collect();
            Ok(jval!({ "algo": "components", "results": results, "count": count }))
        }
        "louvain" => {
            let d = LouvainOptions::default();
            let opts = LouvainOptions {
                max_levels: req.max_levels.unwrap_or(d.max_levels),
                min_gain: req.min_gain.unwrap_or(d.min_gain),
            };
            let (rows, count) = builder.louvain(opts)?;
            let results: Vec<Value> = rows
                .into_iter()
                .take(limit)
                .map(|(id, rep)| jval!({ "id": id.0, "community": rep.0 }))
                .collect();
            Ok(jval!({ "algo": "louvain", "results": results, "count": count }))
        }
        "toposort" => algo_toposort(&builder, &req, limit),
        "cycles" => algo_cycles(&builder, &req, limit),
        "shortest_path" => {
            let (Some(src), Some(dst)) = (req.src, req.dst) else {
                anyhow::bail!("shortest_path requires `src` and `dst`");
            };
            let opts = ShortestPathOptions {
                dir: parse_dir(req.dir.as_deref()),
                weight: req.weight.clone(),
            };
            let found = builder.shortest_path(NodeId(src), NodeId(dst), &opts)?;
            let path = found.map(|p| {
                jval!({
                    "nodes": p.nodes.iter().map(|n| n.0).collect::<Vec<_>>(),
                    "edges": p.edges.iter().map(|e| e.0).collect::<Vec<_>>(),
                    "cost": p.cost,
                })
            });
            Ok(jval!({ "algo": "shortest_path", "found": path.is_some(), "path": path }))
        }
        other => anyhow::bail!(
            "unknown algo `{other}` \
             (expected pagerank|components|shortest_path|louvain|toposort|cycles)"
        ),
    }
}

/// The `toposort` arm of [`algo_logic`].
fn algo_toposort(builder: &AlgoBuilder<'_>, req: &Algo, limit: usize) -> AnyResult<Value> {
    let opts = TopoSortOptions {
        dir: parse_dir(req.dir.as_deref()),
        edge_type: req.edge_type.clone(),
    };
    match builder.toposort(&opts)? {
        TopoOrder::Sorted(order) => {
            let count = order.len();
            let results: Vec<Value> = order
                .into_iter()
                .enumerate()
                .take(limit)
                .map(|(i, t)| jval!({ "id": t.node.0, "order": i, "generation": t.generation }))
                .collect();
            Ok(jval!({ "algo": "toposort", "results": results, "count": count }))
        }
        // A truncated order reads as a complete one, so the cycle is the
        // answer, not a shorter list.
        TopoOrder::Cyclic(node) => {
            anyhow::bail!("no topological order: node {} is on a cycle", node.0)
        }
    }
}

/// The `cycles` arm of [`algo_logic`]. `limit` caps the search itself, so
/// `count` is what was reported rather than what the graph holds.
fn algo_cycles(builder: &AlgoBuilder<'_>, req: &Algo, limit: usize) -> AnyResult<Value> {
    let opts = CyclesOptions {
        edge_type: req.edge_type.clone(),
        limit,
    };
    let results: Vec<Value> = builder
        .cycles(&opts)?
        .into_iter()
        .map(|cycle| jval!({ "cycle": cycle.iter().map(|n| n.0).collect::<Vec<_>>() }))
        .collect();
    Ok(jval!({ "algo": "cycles", "count": results.len(), "results": results }))
}

fn hybrid_logic(db: &Database, req: Hybrid, allow: Option<&EmbedProvider>) -> AnyResult<Value> {
    let plane = db.plane(&req.plane)?;
    let mut b = plane.hybrid();
    if let Some(label) = &req.label {
        b = b.label(label.clone());
    }
    if let Some(prop) = &req.vector_prop {
        let (provider, key_env) =
            wire_provider(req.provider.as_deref(), req.key_env.as_deref(), allow)?;
        let embedder: Box<dyn dr_strange_llm::Embedder> = Box::new(dr_strange_llm::build_provider(
            provider,
            req.embed_model.as_deref(),
            None,
            key_env,
            true,
        )?);
        let reply = embedder.embed(std::slice::from_ref(&req.query))?;
        let vector = reply
            .vectors
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("embedder returned no vector"))?;
        b = b.vector(prop.clone(), vector, parse_metric(req.metric.as_deref()));
    }
    if let Some(prop) = &req.keyword_prop {
        b = b.keyword(prop.clone(), req.query.clone());
    }
    if let Some(hops) = req.graph_hops {
        b = b.graph(hops, req.graph_decay.unwrap_or(0.5));
    }
    if req.w_vector.is_some() || req.w_keyword.is_some() || req.w_graph.is_some() {
        let d = HybridWeights::default();
        b = b.weights(HybridWeights {
            vector: req.w_vector.unwrap_or(d.vector),
            keyword: req.w_keyword.unwrap_or(d.keyword),
            graph: req.w_graph.unwrap_or(d.graph),
        });
    }
    let hits = b.k(req.k.unwrap_or(10)).run()?;
    let mut results = Vec::with_capacity(hits.len());
    for h in &hits {
        let mut obj = match plane.node(h.node)? {
            Some(node) => json::node_to_json_lean(&node),
            None => jval!({ "id": h.node.0 }),
        };
        if let Value::Object(map) = &mut obj {
            map.insert("score".into(), jval!(h.score));
            map.insert(
                "channels".into(),
                jval!({ "vector": h.vector, "keyword": h.keyword, "graph": h.graph }),
            );
        }
        results.push(obj);
    }
    Ok(jval!({ "results": results, "count": results.len() }))
}

fn ask_logic(db: &Database, req: Ask, allow: Option<&EmbedProvider>) -> AnyResult<Value> {
    let plane = db.plane(&req.plane)?;
    let (provider, key_env) =
        wire_provider(req.provider.as_deref(), req.key_env.as_deref(), allow)?;
    let chat =
        dr_strange_llm::build_provider(provider, req.model.as_deref(), None, key_env, false)?;
    // The grounding embedder is optional, so a provider that cannot be
    // *built* degrades to schema-only; a provider that is not *allowed* is
    // refused like the chat one — silence would hide the policy.
    let embedder = match req.embed_provider.as_deref() {
        None => None,
        Some(ep) => {
            let (ep, embed_key_env) = wire_provider(Some(ep), req.embed_key_env.as_deref(), allow)?;
            dr_strange_llm::build_provider(
                ep,
                req.embed_model.as_deref(),
                None,
                embed_key_env,
                true,
            )
            .ok()
        }
    };
    let opts = dr_strange_llm::AskOptions {
        max_attempts: req.max_attempts.unwrap_or(20),
        dry_run: req.dry_run,
        limit: req.limit.unwrap_or(100),
    };
    let res = dr_strange_llm::ask(
        &chat,
        embedder
            .as_ref()
            .map(|e| e as &dyn dr_strange_llm::Embedder),
        &plane,
        &req.question,
        &opts,
    )?;
    // The matched subgraph: nodes + edges among them (source + traversal).
    let results: Vec<Value> = res.nodes.iter().map(json::node_to_json_lean).collect();
    let edges: Vec<Value> = res
        .edges
        .iter()
        .map(|e| {
            jval!({
                "id": e.id.0, "src": e.src.0, "dst": e.dst.0, "type": e.ty,
                "properties": json::properties_to_json(&e.properties),
            })
        })
        .collect();
    Ok(jval!({
        "plans": serde_json::to_value(&res.plans)?,
        "ran": res.ran,
        "attempts": res.attempts,
        "results": results,
        "edges": edges,
        "count": results.len(),
    }))
}

/// Adapts an LLM provider to the parser's `Embedder` seam so a text
/// `SEARCH … NEAR "…"` embeds server-side (key from the process environment,
/// never tool params).
struct LlmEmbedder(Box<dyn dr_strange_llm::Embedder>);
impl dr_strange_parser::Embedder for LlmEmbedder {
    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let reply = self
            .0
            .embed(&[text.to_string()])
            .map_err(|e| e.to_string())?;
        reply
            .vectors
            .into_iter()
            .next()
            .ok_or_else(|| "embedder returned no vector".to_string())
    }
}

/// Pin a plane handle to the snapshot a query's `AS OF` clause names
/// (ROADMAP §4); the native backend is the only one that keeps history.
#[cfg(feature = "native-backend")]
fn pin(p: PlaneHandle<'_>, at: Option<dr_strange_parser::AsOfSpec>) -> AnyResult<PlaneHandle<'_>> {
    use dr_strange_core::AsOf;
    use dr_strange_parser::AsOfSpec;
    Ok(match at {
        None => p,
        Some(AsOfSpec::Seq(seq)) => p.as_of(AsOf::Seq(seq))?,
        Some(AsOfSpec::Time(ms)) => p.as_of(AsOf::Time(ms))?,
    })
}

#[cfg(not(feature = "native-backend"))]
fn pin(p: PlaneHandle<'_>, at: Option<dr_strange_parser::AsOfSpec>) -> AnyResult<PlaneHandle<'_>> {
    if at.is_some() {
        anyhow::bail!("AS OF (time-travel) requires the native backend");
    }
    Ok(p)
}

fn cypher_logic(db: &Database, req: Cypher, allow: Option<&EmbedProvider>) -> AnyResult<Value> {
    let (provider, embed_key_env) =
        wire_provider(req.embed.as_deref(), req.embed_key_env.as_deref(), allow)?;
    // Built eagerly because the parser needs it up front, but tolerantly: most
    // queries never embed anything, and a plain MATCH must not require a
    // provider. The reason is kept rather than dropped — without it a query
    // that *does* need an embedder reports only "needs an embedding provider
    // (set the API key)", which misdirects when the real cause was the
    // provider spec (an unusable base URL, or a model the endpoint requires).
    let built = dr_strange_llm::build_provider(
        provider,
        req.embed_model.as_deref(),
        None,
        embed_key_env,
        true,
    );
    let why_no_embedder = built.as_ref().err().map(|e| e.to_string());
    let embedder = built.ok().map(|p| LlmEmbedder(Box::new(p)));
    // Resolve `$name` placeholders from the params object.
    let mut params = dr_strange_parser::Params::new();
    for (k, v) in &req.params {
        params.insert(k.clone(), json::json_to_value(v)?);
    }
    let stmt = dr_strange_parser::parse_statement_full(
        &req.query,
        embedder
            .as_ref()
            .map(|e| e as &dyn dr_strange_parser::Embedder),
        &params,
    )
    .map_err(|e| {
        // The grammar travels with the failure, not with the tool listing:
        // an agent reads it at the one moment it needs it, and only the
        // clauses its statement reached for.
        let hint = dr_strange_parser::grammar_hint(&req.query);
        match &why_no_embedder {
            Some(cause) => {
                anyhow::anyhow!("{e} — embedding provider '{provider}': {cause}\n\n{hint}")
            }
            None => anyhow::anyhow!("{e}\n\n{hint}"),
        }
    })?;
    let plane = db.plane(&req.plane)?;
    let answer = match stmt {
        dr_strange_parser::Statement::Read(read) => {
            let pinned = pin(plane, read.as_of)?;
            let q = pinned.query_from_plan(read.plan);
            if q.plan().project.is_some() {
                json::table_to_json(&q.table()?)
            } else {
                let rows = q.scored_nodes()?;
                // A digested plane answers in the compact text every agent verb
                // speaks — a line per node, `context` on any key expands it —
                // rather than a JSON record apiece. Planes an agent built for
                // itself keep the records: those are its own shapes to read.
                match mirrored_commit(&pinned)? {
                    Some(_) => Value::String(dr_strange_core::compact::records(&pinned, &rows)?),
                    None => scored_rows(&rows),
                }
            }
        }
        dr_strange_parser::Statement::Write(w) => {
            // The same bar `drop_plane` sets: what destroys is confirmed, what
            // adds is not. Checked before the mirror test so the answer to a
            // destructive statement is one refusal, not two in turn.
            if !req.confirm && destroys(&req.query) {
                anyhow::bail!(
                    "refusing to run a DELETE/REMOVE on plane `{}` without \
                     `confirm: true` — it destroys nodes, edges, labels or \
                     properties; pass confirm=true to run it (CREATE/MERGE/SET \
                     need no confirmation)",
                    req.plane
                );
            }
            if let Some(commit) = mirrored_commit(&plane)? {
                anyhow::bail!(
                    "plane `{}` mirrors a source tree (synced at commit {}); \
                     CREATE/MERGE/SET/REMOVE/DELETE are refused on it. The next \
                     digest or watch fold reconciles the plane against the tree: \
                     edits to parser-owned nodes are overwritten and deletions \
                     re-created, so a cypher write here is silently undone. \
                     Annotate it with write_nodes/write_edges — nodes they add \
                     are not parser-owned and a fold leaves them alone — or \
                     write to a plane of your own (create_plane).",
                    req.plane,
                    &commit[..12.min(commit.len())]
                );
            }
            let s = w.apply(&plane).map_err(|e| anyhow::anyhow!("{e}"))?;
            jval!({
                "nodes_created": s.nodes_created,
                "edges_created": s.edges_created,
                "props_set": s.props_set,
                "labels_set": s.labels_set,
                "nodes_deleted": s.nodes_deleted,
                "edges_deleted": s.edges_deleted,
            })
        }
    };
    // An agent's query is a query the database ran, and the history is of what
    // it ran — the same list the dashboard offers back and `drsg queries`
    // prints. Recorded here, after the answer: what failed is not history.
    // Failing to record is not a reason to fail the query that succeeded.
    if let Err(e) = db.record_query(&req.plane, &req.query, Database::DEFAULT_HISTORY) {
        tracing::debug!(error = %e, "could not record the query");
    }
    Ok(answer)
}

/// The property an auto-generated embedding is written to — the same one
/// `digest` writes and `search` reads, so an agent's writes and a digest's land
/// in one index rather than two.
const EMBED_PROP: &str = "embedding";

fn write_nodes_logic(
    db: &Database,
    req: WriteNodes,
    embedder: Option<&dyn dr_strange_llm::Embedder>,
) -> AnyResult<Value> {
    let p = db.plane(&req.plane)?;

    // Decode before embedding: a batch that cannot decode should fail before it
    // costs a provider call.
    let mut decoded: Vec<(NodeInput, Properties)> = Vec::with_capacity(req.nodes.len());
    for node in req.nodes {
        let props = match &node.properties {
            Some(v) => json::json_to_properties(v)?,
            None => Properties::new(),
        };
        decoded.push((node, props));
    }

    let mut embedded = 0usize;
    if let Some(embedder) = embedder {
        // A node that already carries a vector is left alone: a caller who
        // supplied their own embedding always wins over the server's guess.
        let targets: Vec<usize> = decoded
            .iter()
            .enumerate()
            .filter(|(_, (_, props))| !props.contains_key(EMBED_PROP))
            .map(|(i, _)| i)
            .collect();
        if !targets.is_empty() {
            let texts: Vec<String> = targets
                .iter()
                .map(|&i| {
                    let (node, props) = &decoded[i];
                    dr_strange_llm::entity_text(
                        node.external_key.as_deref().unwrap_or(""),
                        &node.labels,
                        props,
                    )
                    .trim()
                    .to_string()
                })
                .collect();
            // One call for the whole batch, not one per node: these are network
            // round-trips on a blocking thread, so a fifty-node write should
            // cost one of them rather than fifty.
            let reply = embedder.embed(&texts)?;
            // Positional: vector `n` belongs to text `n`. A provider returning a
            // different count would silently misassign every vector after the
            // gap, so refuse rather than zip and hope.
            if reply.vectors.len() != texts.len() {
                anyhow::bail!(
                    "embedder returned {} vectors for {} texts; refusing to guess which is which",
                    reply.vectors.len(),
                    texts.len()
                );
            }
            for (&i, vector) in targets.iter().zip(reply.vectors) {
                decoded[i]
                    .1
                    .insert(EMBED_PROP.into(), PropDesc::new(PropValue::Vector(vector)));
                embedded += 1;
            }
        }
    }

    // Split first: `BulkNode` borrows its labels as `&[&str]`, so the owned
    // `String`s have to sit still while the properties move out from under
    // them.
    let (inputs, props): (Vec<NodeInput>, Vec<Properties>) = decoded.into_iter().unzip();
    let label_refs: Vec<Vec<&str>> = inputs
        .iter()
        .map(|node| node.labels.iter().map(String::as_str).collect())
        .collect();
    let nodes: Vec<BulkNode> = props
        .into_iter()
        .enumerate()
        .map(|(i, props)| BulkNode {
            external_key: inputs[i].external_key.as_deref(),
            labels: &label_refs[i],
            props,
        })
        .collect();

    let mut txn = p.write()?;
    let stats = txn.bulk_upsert(nodes, Vec::new(), req.on_conflict.into())?;
    let kept: Vec<u64> = stats.existing.iter().map(|&(_, id)| id.0).collect();
    let created: Vec<u64> = stats
        .node_ids
        .iter()
        .enumerate()
        .filter(|(i, _)| !stats.existing.iter().any(|&(j, _)| j == *i))
        .map(|(_, id)| id.0)
        .collect();
    txn.commit()?;
    // `existing` is empty under the default, so a caller that never asked for
    // a policy sees exactly the reply it saw before.
    Ok(jval!({ "created": created, "existing": kept, "embedded": embedded }))
}

fn write_edges_logic(db: &Database, req: WriteEdges) -> AnyResult<Value> {
    let p = db.plane(&req.plane)?;
    let mut txn = p.write()?;
    let mut count = 0u64;
    for edge in req.edges {
        let src = p
            .node_by_key(&edge.src_key)?
            .ok_or_else(|| anyhow::anyhow!("unknown src_key '{}'", edge.src_key))?;
        let dst = p
            .node_by_key(&edge.dst_key)?
            .ok_or_else(|| anyhow::anyhow!("unknown dst_key '{}'", edge.dst_key))?;
        let props = match &edge.properties {
            Some(v) => json::json_to_properties(v)?,
            None => Properties::new(),
        };
        txn.create_edge(src.id, dst.id, &edge.ty, props)?;
        count += 1;
    }
    txn.commit()?;
    Ok(jval!({ "created": count }))
}

fn create_plane_logic(db: &Database, req: CreatePlane) -> AnyResult<Value> {
    let handle = db.create_plane(&req.name, Properties::new())?;
    Ok(jval!({ "id": handle.id().0, "name": req.name }))
}

fn drop_plane_logic(db: &Database, req: DropPlane) -> AnyResult<Value> {
    let id = db.plane(&req.name)?.id();
    db.drop_plane(id)?;
    Ok(jval!({ "dropped": req.name }))
}

fn digest_logic(
    db: &Database,
    req: Digest,
    tuning: DigestTuning,
    local_files: bool,
    allow: Option<&EmbedProvider>,
) -> AnyResult<Value> {
    use std::time::{SystemTime, UNIX_EPOCH};

    // Applying rewrites the plane, so it is confirmed as `drop_plane` is —
    // and refused here, before the document is read or a provider called,
    // so a missing confirmation costs nothing but the retry.
    if req.apply && !req.confirm {
        anyhow::bail!(
            "refusing to apply a digest to plane `{}` without `confirm: true` — \
             apply writes the extraction into the plane (and on a mirrored \
             plane reconciles it against the tree); dry-run first if unsure, \
             then call again with apply=true and confirm=true",
            req.plane
        );
    }

    let (mut facts, ran_plugins) = resolve_input(&req, local_files)?;

    // Parsed before anything expensive: a typo should not cost a provider call.
    let mode = match req.mode.as_deref() {
        None => dr_strange_llm::DigestMode::default(),
        Some(m) => dr_strange_llm::DigestMode::parse(m)
            .ok_or_else(|| anyhow::anyhow!("unknown digest mode `{m}`"))?,
    };

    let p = db.plane(&req.plane)?;
    let run_id = format!(
        "mcp-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    let source = req.source.clone().unwrap_or_else(|| "mcp-digest".into());
    dr_strange_llm::stamp_run(&mut facts, &source, &run_id);

    // Kept before `fold` merges the parser's account into the digest's: the
    // plane's copy is the one a later reader has, and only this half knows
    // what the *tree* could not be read.
    let preprocess_account = facts.report.clone();

    // The §11 headline: an input that yields only facts is digested with **no
    // model call at all** — no provider constructed, no key read from the
    // environment, no request made.
    let result = if facts.needs_model() {
        {
            // A provider a request names is a preset or the operator's own; a base
            // URL would make the server POST wherever a caller says, with a key
            // from its own environment.
            let chat = wire_provider(req.chat.as_deref(), req.key_env.as_deref(), allow)?;
            let embed = match req.embed.as_deref() {
                Some(e) => wire_provider(Some(e), req.embed_key_env.as_deref(), allow)?,
                None => chat,
            };
            let run = DigestRun {
                source,
                run_id,
                mode,
                chat,
                embed,
            };
            run_digest(facts, &req, &tuning, &p, run)?
        }
    } else {
        dr_strange_llm::fold(facts, dr_strange_llm::DigestResult::default())
    };
    let r = &result.report;
    let mut out = jval!({
        "applied": req.apply,
        "report": {
            "chunks": r.chunks,
            "entities": r.entities,
            "relations": r.relations,
            "linked": r.linked,
            "dropped_relations": r.dropped_relations,
            "chat_requests": r.chat_requests,
            "input_tokens": r.input_tokens,
            "output_tokens": r.output_tokens,
            "embed_tokens": r.embed_tokens,
            // What a preprocessor skipped or could not resolve. An agent
            // reading a thinner graph than it expected should be able to see
            // why here, rather than re-running the ingest to find out.
            "notes": r.notes,
        },
    });

    if req.apply {
        let mut txn = p.write()?;
        let stats = result.apply(&p, &mut txn)?;
        txn.commit()?;
        // What this ingest could and could not read, kept on the plane: the
        // report above answers the caller who asked for it, and this answers
        // every later reader who was not here.
        dr_strange_llm::record_ledger(db, &req.plane, &preprocess_account, &ran_plugins)?;
        // And what the graph was built *under*, which the ledger cannot say: it
        // lists only handlers that produced facts (issue #39).
        dr_strange_llm::record_built_by(db, &req.plane, &ran_plugins)?;
        out["nodes_written"] = jval!(stats.written.nodes);
        out["edges_written"] = jval!(stats.written.edges);
        // Named, not just counted: an agent that proposed an entity the plane
        // already knew should be told, or it will keep re-proposing it.
        out["nodes_skipped"] = jval!(stats.skipped.len());
        out["skipped_keys"] = jval!(stats.skipped);
    } else {
        // Dry-run: return the proposed graph (capped) so the agent can inspect
        // before a second call with apply=true.
        let nodes: Vec<Value> = result
            .nodes
            .iter()
            .take(50)
            .map(|n| {
                jval!({
                    "key": n.key,
                    "label": n.label,
                    "properties": json::properties_to_json_lean(&n.props),
                })
            })
            .collect();
        let edges: Vec<Value> = result
            .edges
            .iter()
            .take(100)
            .map(|e| jval!({ "src": e.src, "type": e.ty, "dst": e.dst }))
            .collect();
        out["proposal"] = jval!({ "nodes": nodes, "edges": edges });
    }
    Ok(out)
}

/// `snippet`'s body. `fallback_root` is the tree the process was started with,
/// used only when the plane does not record one of its own.
/// Most lines one `snippet` answer carries. Past this a body is read in
/// ranges, which the answer spells out.
const SNIPPET_CAP: usize = 400;

/// The tree `plane` records having been parsed from (`synced_root`), if any.
///
/// Reading it is [`TreeAccess`]'s decision, not this function's: the property
/// is data — `plane.set_props` writes it — and on a shared server data does
/// not choose which directories the process opens.
pub(crate) fn recorded_root(plane: &PlaneHandle<'_>) -> Option<std::path::PathBuf> {
    match plane
        .properties()
        .ok()?
        .get("synced_root")
        .map(|d| &d.value)
    {
        Some(PropValue::Str(r)) => Some(std::path::PathBuf::from(r)),
        _ => None,
    }
}

/// `lines` numbered from `first`, one per line, as `snippet` prints source.
pub(crate) fn numbered<'a>(first: usize, lines: impl Iterator<Item = &'a str>) -> String {
    lines
        .enumerate()
        .map(|(i, l)| format!("{:>5} | {l}\n", first + i))
        .collect()
}

/// `snippet`'s range form: `path:line` or `path:start-end`. A path is told
/// from a symbol by looking like one — a separator or an extension, and no
/// `::` — so `src/lib.rs:12` is a range and `a::b` never is.
fn parse_range(name: &str) -> Option<(&str, usize, usize)> {
    let (path, span) = name.rsplit_once(':')?;
    if path.is_empty() || path.contains("::") || !(path.contains('/') || path.contains('.')) {
        return None;
    }
    let (start, end) = match span.split_once('-') {
        Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
        None => {
            let line: usize = span.parse().ok()?;
            (line, line)
        }
    };
    (start >= 1 && end >= start).then_some((path, start, end))
}

/// Lines `start..=end` of `file` under `root`, numbered, with the symbol the
/// range opens in when the plane knows one — so a range read is still
/// anchored to a key `context` can take.
fn read_range(
    root: &std::path::Path,
    file: &str,
    start: usize,
    end: usize,
    symbols: Option<&SymbolIndex>,
) -> AnyResult<String> {
    let text = std::fs::read_to_string(contained(root, file)?)
        .map_err(|e| anyhow::anyhow!("reading {file}: {e}"))?;
    let total = text.lines().count();
    if start > total {
        anyhow::bail!("{file} has {total} lines; line {start} is past its end");
    }
    let end = end.min(total).min(start + SNIPPET_CAP - 1);
    let slice: Vec<&str> = text.lines().skip(start - 1).take(end + 1 - start).collect();
    let mut out = format!("{file}:{start}-{end} ({} lines of {total})\n", slice.len());
    if let Some(key) = symbols.and_then(|s| s.enclosing(file, start)) {
        out.push_str(&format!("in {key}\n"));
    }
    out.push_str(&numbered(start, slice.iter().copied()));
    if end < total {
        out.push_str(&format!(
            "… {file} continues to line {total}; snippet {file}:{}-{} reads on\n",
            end + 1,
            (end + SNIPPET_CAP).min(total)
        ));
    }
    Ok(out)
}

/// `grep`'s body: the text search over `root`, with each hit placed in the
/// symbol it falls inside.
///
/// Shared with the CLI rather than inlined in the tool, so the two surfaces
/// cannot drift — the same reason `context` and the rest live in
/// `dr_strange_core::compact` and are called from both.
pub fn grep_logic(db: &Database, root: &std::path::Path, req: GrepReq) -> AnyResult<Value> {
    grep_logic_in(db, TreeAccess::local(Some(root)), req)
}

/// [`grep_logic`] under an explicit tree policy — what the served `/mcp`
/// uses, where the tree searched is the named plane's own.
///
/// A plane and a tree have to agree: searching one repository's files while
/// placing the hits in another repository's symbols would attribute every hit
/// to the wrong place, which is worse than refusing. So a plane that records
/// its own root is searched *there*, and one whose root this process may not
/// read says so rather than falling back to a tree it was not asked about
/// (issue #44).
pub fn grep_logic_in(db: &Database, access: TreeAccess<'_>, req: GrepReq) -> AnyResult<Value> {
    // The plane the hits are placed in: the one asked for, else the one
    // parsed from the attached tree. None is fine — hits still come back,
    // only without a symbol beside them.
    let plane = match &req.plane {
        Some(name) => Some(db.plane(name)?),
        None => match access.attached {
            Some(root) => plane_for_root(db, root)?,
            None => None,
        },
    };
    let root = match &plane {
        Some(p) => access.plane_root(recorded_root(p).as_deref())?,
        None => access.attached.map(std::path::Path::to_path_buf),
    };
    let Some(root) = root else {
        anyhow::bail!(
            "no source tree to search — this plane records none and this server \
             has none attached; `serve watch` attaches its --dir, and a mounted \
             plane is searched in the tree it records"
        );
    };
    let symbols = plane.as_ref().map(SymbolIndex::from_plane).transpose()?;
    Ok(Value::String(grep_tree(&root, &req, symbols.as_ref())?))
}

/// `snippet`'s body. `fallback_root` is the tree the process was started with,
/// used only when the plane does not record one of its own.
pub fn snippet_logic(
    db: &Database,
    fallback_root: Option<&std::path::Path>,
    req: SnippetReq,
) -> AnyResult<Value> {
    snippet_logic_in(db, TreeAccess::local(fallback_root), req)
}

/// [`snippet_logic`] under an explicit tree policy — what the served `/mcp`
/// uses, where a plane's own root is not automatically readable.
pub fn snippet_logic_in(
    db: &Database,
    access: TreeAccess<'_>,
    req: SnippetReq,
) -> AnyResult<Value> {
    let plane = db.plane(&req.plane)?;
    let root = access.plane_root(recorded_root(&plane).as_deref())?;
    let root = root.as_deref();
    let no_tree = || {
        anyhow::anyhow!(
            "no stored source, and no source tree for this plane — the plane \
             records no `synced_root` and none is attached to this server; \
             digest with include_source, or attach the tree (`serve watch` \
             does; [server] source_root otherwise)"
        )
    };

    if let Some((file, start, end)) = parse_range(&req.name) {
        let root = root.ok_or_else(no_tree)?;
        let symbols = SymbolIndex::from_plane(&plane)?;
        return Ok(Value::String(read_range(
            root,
            file,
            start,
            end,
            Some(&symbols),
        )?));
    }

    let node = match dr_strange_core::compact::resolve(&plane, &req.name)? {
        dr_strange_core::compact::Resolved::One(n) => n,
        dr_strange_core::compact::Resolved::Many(hits) => {
            anyhow::bail!(
                "{}",
                dr_strange_core::compact::candidates(&req.name, &hits).trim_end()
            );
        }
        dr_strange_core::compact::Resolved::None => {
            anyhow::bail!(
                "no symbol matches `{}` in this plane — `grep` finds the text and \
                 names the symbol it sits in; `snippet <path>:<line>[-<end>]` \
                 reads a range of a file",
                req.name
            );
        }
    };
    let key = node.external_key.clone().unwrap_or_default();
    let next_call = format!("context {key} — callers, callees and every other edge\n");
    // The digest's own copy first — exact by construction.
    if let Some(dr_strange_core::PropValue::Str(src)) =
        node.properties.get("source").map(|d| &d.value)
    {
        let mut out = src.clone();
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&next_call);
        return Ok(Value::String(out));
    }
    let file =
        ["file", "path"]
            .iter()
            .find_map(|k| match node.properties.get(*k).map(|d| &d.value) {
                Some(dr_strange_core::PropValue::Str(f)) => Some(f.clone()),
                _ => None,
            });
    let line = match node.properties.get("line").map(|d| &d.value) {
        Some(dr_strange_core::PropValue::Int(l)) => Some(*l as usize),
        _ => None,
    };
    let (Some(root), Some(file), Some(line)) = (root, file, line) else {
        return Err(no_tree());
    };
    // Where the declaration stops, when the parser recorded it. Without it
    // this had to guess a fixed number of lines after the first, which on a
    // short function spent most of the answer on whatever followed it and on
    // a long one stopped in the middle.
    let end_line = match node.properties.get("end_line").map(|d| &d.value) {
        Some(dr_strange_core::PropValue::Int(l)) => Some(*l as usize),
        _ => None,
    };
    // The property is data the parser wrote, not a path the operator chose:
    // it is contained the same way an argument is.
    let text = std::fs::read_to_string(contained(root, &file)?)
        .map_err(|e| anyhow::anyhow!("reading {file}: {e}"))?;
    // An explicit `lines` still wins; the extent is only the default, and a
    // node whose parser records none keeps the old fixed guess.
    let extent = end_line
        .filter(|end| *end >= line)
        .map(|end| end - line + 1)
        .unwrap_or(40);
    let want = req.lines.unwrap_or(extent).clamp(1, SNIPPET_CAP);
    let start = line.saturating_sub(1);
    let total = text.lines().count();
    let slice: Vec<&str> = text.lines().skip(start).take(want).collect();
    let mut out = format!("{file}:{line} ({} lines)\n", slice.len());
    out.push_str(&numbered(start + 1, slice.iter().copied()));
    let shown_through = start + slice.len();
    // "Reads on" means *this symbol* has more, not that the file does. Once
    // the parser records where a declaration ends, a complete one is complete
    // — saying it continues would send a reader after the next declaration
    // under the impression it was still in this one.
    let complete = end_line.is_some_and(|end| shown_through >= end);
    if shown_through < total && !complete {
        out.push_str(&format!(
            "… continues; snippet {file}:{}-{} reads on (or raise `lines`)\n",
            shown_through + 1,
            (shown_through + want).min(total)
        ));
    }
    out.push_str(&next_call);
    Ok(Value::String(out))
}

// ---- tools (rmcp wrappers) ------------------------------------------------

/// Rebuild `plane` from the tree it was parsed from (issue #39).
///
/// The cure for the warning `plugin_drift` raises: an incremental fold applies a
/// newly installed plugin to the files one commit touched, so the rest of the
/// tree keeps whatever the old set made of it. Only re-reading everything makes
/// the graph one thing again.
///
/// The tree is the plane's own `synced_root` — not the caller's guess — so this
/// cannot be pointed at a directory the plane was never built from. A plane that
/// records no root was not built from a tree, and says so instead of inventing
/// one.
fn rebuild_logic(db: &Database, req: Rebuild) -> AnyResult<Value> {
    let plane = db.plane(&req.plane)?;
    let props = plane.properties()?;
    let root = props
        .get(dr_strange_core::compact::SYNC_ROOT_PROP)
        .and_then(|d| d.value.as_text().map(|t| t.into_owned()))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "plane `{}` records no source directory, so there is nothing to \
                 rebuild it from — it was not built by `digest <path>` or `serve watch`",
                req.plane
            )
        })?;
    let dir = std::path::Path::new(&root);
    if !dir.is_dir() {
        anyhow::bail!(
            "plane `{}` was built from {root}, which is not readable here",
            req.plane
        );
    }

    let host =
        dr_strange_llm::LocalFiles::new(dir).map_err(|e| anyhow::anyhow!("reading {root}: {e}"))?;
    // The store's defaults, as a fold uses them: a rebuild must read the tree
    // the same way the watcher would, or it would trade one inconsistency for
    // another.
    let plugins = dr_strange_llm::Plugins::load(&dr_strange_llm::PluginConfig::default())?;
    let stats = dr_strange_llm::resync(db, &req.plane, &host, &plugins, &root, "mcp-rebuild")?;

    // `resync` drops the plane, taking the sync point with it. Put it back, or
    // the next watcher start reports a plane it cannot compare to the
    // repository and folds forward from HEAD.
    if let Ok(head) = dr_strange_llm::git::Git::new(dir).run(&["rev-parse", "HEAD"])
        && let Ok(head) = String::from_utf8(head)
    {
        let plane = db.plane(&req.plane)?;
        let mut props = plane.properties()?;
        props.insert(
            dr_strange_core::compact::SYNC_COMMIT_PROP.into(),
            PropDesc::described(
                "commit HEAD was at when these facts were parsed",
                PropValue::Str(head.trim().to_string()),
            ),
        );
        props.insert(
            dr_strange_core::compact::SYNC_ROOT_PROP.into(),
            PropDesc::described(
                "directory the facts were parsed from",
                PropValue::Str(root.clone()),
            ),
        );
        plane.set_properties(props)?;
    }
    // And the warning that sent the caller here clears itself.
    dr_strange_llm::note_plugin_drift(db, &req.plane, &plugins.manifests())?;

    Ok(Value::String(format!(
        "rebuilt `{}` from {root}: {} node(s) loaded, {} edge(s) written\n\
         the graph is now one parse of the whole tree; what was half-parsed is not\n",
        req.plane, stats.nodes_loaded, stats.edges_written
    )))
}

#[tool_router(router = tool_router)]
impl DrStrange {
    #[tool(description = "List all planes with their node/edge counts and \
        properties — including `synced_root` (the canonical source \
        directory) and `synced_commit` when the plane was created by \
        `digest`/`serve watch`, and `source_tree`: whether that directory is \
        readable here, so `snippet` reads it and (when it is the tree this \
        server watches) `grep` searches it. Match `synced_root` against the \
        caller's cwd to find the right plane instead of relying on any \
        tool's default.")]
    async fn list_planes(&self) -> Result<CallToolResult, rmcp::ErrorData> {
        let root = self.source_root.clone();
        let instance = self.instance.clone();
        self.run("list_planes", move |db| {
            list_planes_logic(db, instance.as_deref(), root.as_deref())
        })
        .await
    }

    #[tool(description = "The soft-schema catalog for a plane: labels, property \
        types and descriptions, edge-type connectivity, counts.")]
    async fn describe_plane(
        &self,
        Parameters(req): Parameters<PlaneOnly>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("describe_plane", req, move |db, req| {
            describe_plane_logic(db, req)
        })
        .await
    }

    #[tool(description = "The primary code-context tool: one symbol's whole \
        neighborhood in a single call — definition, signature, doc comment, \
        fields, callers with call sites, callees, containment and every \
        other edge, as compact text. Where two parsers described the same \
        lines and neither could name the other's key, it also lists what \
        holds this node and what it holds by span (`inside (by span)` / \
        `holds (by span)`) — position, never an edge, and silent unless no \
        edge already relates the pair: that is how an SQL statement in a \
        string literal names the function that issues it. Accepts a fuzzy \
        name (exact key, `::name`/`.name` suffix, or substring); ambiguity \
        returns the candidates. Use this first for any \
        what-is/who-calls/what-calls/what-encloses question, before \
        opening the file: it answers what a grep-then-read \
        loop reconstructs, in one call, and `snippet` gives the body when \
        the text itself is needed. On a module or file node it lists what \
        the file defines.")]
    async fn context(
        &self,
        Parameters(req): Parameters<SymbolReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("context", req, move |db, req| {
            compact_logic(db, req, dr_strange_core::compact::context)
        })
        .await
    }

    #[tool(description = "Semantic lookup when no identifier is known: embeds \
        the query text and returns the closest symbols by meaning (cosine \
        over the plane's `embedding` vectors), best hit expanded. Requires \
        the plane to be vectorized and the server to have an embed provider \
        configured.")]
    async fn search(
        &self,
        Parameters(req): Parameters<SearchReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let embed = self.embed.clone();
        self.run_in("search", req, move |db, req| {
            let Some(cfg) = &embed else {
                // The section is `[digest]`, and saying `[server]` was worse
                // than saying nothing: `[server]` denies unknown fields, so an
                // operator who followed this hint got a server that would not
                // start.
                anyhow::bail!(
                    "no embed provider configured on this server — set \
                     `[digest] embed_provider` in drsg.toml (with \
                     `embed_key_env` naming the environment variable that \
                     holds the key), then restart; `grep` searches the tree by \
                     text without one"
                );
            };
            let embedder = dr_strange_llm::build_provider(
                &cfg.provider,
                cfg.model.as_deref(),
                None,
                cfg.key_env.as_deref(),
                true,
            )?;
            let text = dr_strange_llm::semantic_search(
                db,
                &req.plane,
                &req.query,
                &embedder,
                req.k.unwrap_or(8),
            )?;
            Ok(Value::String(text))
        })
        .await
    }

    #[tool(description = "Text search over the source tree behind the graph — \
        use this instead of a shell `rg`/`grep`: the tree is attached, and \
        each hit names the symbol it falls in, so the next call is `context` \
        or `snippet` on that key rather than a `sed`. `file:line: text` per \
        hit; `regex: true` for Rust regex syntax, `path` to scope to a \
        directory, file or `.ext`, `context: n` for surrounding lines (`-` \
        marks them, as `rg -C`). For log messages, config values, comments — \
        anything the graph does not model — and for finding where to point \
        `context` when the name is only half known. Searches every file the \
        tree holds, docs and config as much as code, but not what its ignore \
        files exclude — `all_files: true` for build output and vendored \
        trees.")]
    async fn grep(
        &self,
        Parameters(req): Parameters<GrepReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let root = self.source_root.clone();
        let granted = self.mount_root.clone();
        let plane_roots = self.local_files;
        self.run_in("grep", req, move |db, req| {
            let access = TreeAccess {
                attached: root.as_deref(),
                granted: granted.as_deref(),
                plane_roots,
            };
            grep_logic_in(db, access, req)
        })
        .await
    }

    #[tool(description = "How one symbol reaches another: the shortest \
        recorded CALLS path, one hop per line; tries the reverse direction \
        and says so when the forward holds nothing. Fuzzy names.")]
    async fn trace(
        &self,
        Parameters(req): Parameters<TraceReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("trace", req, move |db, req| {
            let plane = db.plane(&req.plane)?;
            Ok(Value::String(dr_strange_core::compact::trace(
                &plane, &req.from, &req.to,
            )?))
        })
        .await
    }

    #[tool(description = "Blast radius: everything reaching this symbol \
        through incoming structural edges (CALLS, REFERENCES, INSTANTIATES, \
        IMPORTS, EXTENDS, IMPLEMENTS, USES_TYPE — so a type's radius includes \
        what is typed by it, not only what builds it), grouped by distance \
        with exact counts. What the parse could not bind — a macro's dispatch, \
        an untyped receiver — is counted beside the total and never in it, so a \
        zero says whether it is an absence or a boundary. Fuzzy name; depth \
        defaults to 3. `across` widens \
        it past this repository: with `attached` (the planes this one \
        attaches) or `all` (every plane this instance holds) the answer also \
        names the graphs the radius reaches, by the keys they already state \
        — a build coordinate this plane's manifests publish, and a symbol \
        their source references. That is the question a shared library asks: \
        which repositories a change in it reaches.")]
    async fn impact(
        &self,
        Parameters(req): Parameters<ImpactReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let remote = self.remote.clone();
        let instance = self.instance.clone();
        self.run_in("impact", req, move |db, req| {
            let ask = dr_strange_core::compact::Impact {
                plane: &req.plane,
                name: &req.name,
                depth: req.depth.unwrap_or(3),
                across: across_scope(req.across.as_deref())?,
                instance: instance.as_deref(),
                remote: remote.as_deref(),
            };
            Ok(Value::String(match req.report {
                true => dr_strange_core::compact::impact_report(db, ask)?,
                false => dr_strange_core::compact::impact(db, ask)?,
            }))
        })
        .await
    }

    #[tool(description = "Record a plane this one may ask: a plane on this \
        instance (no `url`), or one served by another drsg (`url`). An \
        attachment carries no question of its own — it is the one fact that \
        lets a verb reach a second graph, and every verb that crosses graphs \
        reads it, so a frontend and its backend, or a shared library and the \
        repositories that depend on it, can be asked as one. Takes effect at \
        once, on a running server. A local attachment is verified and the \
        error names the planes there are; a `url` is recorded as given and \
        nothing is contacted until a verb asks it something. The link points \
        one way — set `both` to record the way back too, so either plane can \
        ask the other.")]
    async fn attach(
        &self,
        Parameters(req): Parameters<AttachReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("attach", req, move |db, req| {
            let a = dr_strange_core::attach::Attach {
                at: dr_strange_core::attach::Attachment::new(req.name, req.as_plane, req.url),
                both: req.both,
            };
            Ok(Value::String(dr_strange_core::attach::attach(
                db, &req.plane, a,
            )?))
        })
        .await
    }

    #[tool(description = "Forget an attachment, by the name it was attached \
        under. An absent name is reported rather than an error: it leaves the \
        plane in the state asked for. Deletes nothing but the record — the \
        plane it named is untouched.")]
    async fn detach(
        &self,
        Parameters(req): Parameters<DetachReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("detach", req, move |db, req| {
            Ok(Value::String(dr_strange_core::attach::detach(
                db, &req.plane, &req.name,
            )?))
        })
        .await
    }

    #[tool(description = "Serve the planes of another database alongside this \
        one's, now, without a restart. One process can then answer for many \
        repositories — each digested into its own store, keeping its own \
        writer and its own plane names — where serving each would otherwise \
        cost a process and a port. `path` is the database directory; it must \
        sit under the directory this server was granted, and it must already \
        be a database (this opens one, it does not create one). `as` prefixes \
        the mount's plane names, for a repository whose plane name is already \
        taken here. A store another process holds is refused, so stop that \
        server first.")]
    async fn mount(
        &self,
        Parameters(req): Parameters<MountReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let instance = self.instance.clone();
        let grant = self.mount_root.clone();
        self.run("mount", move |_| {
            let instance = instance.ok_or_else(|| {
                anyhow::anyhow!("this surface serves one database and mounts nothing")
            })?;
            let grant = grant.ok_or_else(|| {
                anyhow::anyhow!(
                    "this server mounts nothing: it was given no \
                     `[server] mount_root` to open databases from"
                )
            })?;
            let mounted = instance.mount(dr_strange_core::Mounting {
                path: std::path::Path::new(&req.path),
                as_prefix: req.as_prefix.as_deref(),
                grant: Some(&grant),
                remember: true,
            })?;
            Ok(jval!({
                "name": mounted.mount.name,
                "path": mounted.mount.path.display().to_string(),
                "planes": mounted.mount.planes,
                "skipped": mounted.skipped,
            }))
        })
        .await
    }

    #[tool(description = "Stop serving a mounted database, releasing its \
        store's lock so another process can open it. An absent name is \
        reported rather than an error. Deletes nothing: the store and its \
        planes stay where they are.")]
    async fn unmount(
        &self,
        Parameters(req): Parameters<UnmountReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let instance = self.instance.clone();
        self.run("unmount", move |_| {
            let instance = instance.ok_or_else(|| {
                anyhow::anyhow!("this surface serves one database and mounts nothing")
            })?;
            Ok(match instance.unmount(&req.name)? {
                Some(m) => jval!({
                    "unmounted": true,
                    "name": m.name,
                    "path": m.path.display().to_string(),
                    "planes": m.planes,
                    "freed": m.freed,
                }),
                None => jval!({ "unmounted": false, "name": req.name }),
            })
        })
        .await
    }

    #[tool(description = "What this server serves and where each part came \
        from: every mounted database with its directory and planes, and every \
        plane with the source tree it was parsed from. Call it to learn which \
        plane a working directory belongs to — match the directory against \
        each plane's `synced_root` — and which repositories this one process \
        can answer for.")]
    async fn mounts(&self) -> Result<CallToolResult, rmcp::ErrorData> {
        let instance = self.instance.clone();
        let grant = self.mount_root.clone();
        self.run("mounts", move |db| {
            let mounts = match &instance {
                Some(inst) => inst
                    .mounts()
                    .iter()
                    .map(|m| {
                        jval!({
                            "name": m.name,
                            "path": m.path.display().to_string(),
                            "planes": m.planes,
                            "prefixed": m.prefixed,
                        })
                    })
                    .collect(),
                None => Vec::new(),
            };
            let mut planes = Vec::new();
            let served: Vec<(String, Option<String>)> = match &instance {
                Some(inst) => inst
                    .planes()?
                    .into_iter()
                    .map(|s| (s.plane, s.mount))
                    .collect(),
                None => db
                    .planes()?
                    .into_iter()
                    .map(|(_, name)| (name, None))
                    .collect(),
            };
            for (name, mount) in served {
                let held = match &instance {
                    Some(inst) => Some(inst.serving(&name)?),
                    None => None,
                };
                let (holder, within) = match &held {
                    Some(at) => (at.db.as_ref(), at.plane.as_str()),
                    None => (db, name.as_str()),
                };
                let root = holder.plane(within)?.properties().ok().and_then(|props| {
                    match props.get("synced_root").map(|d| &d.value) {
                        Some(dr_strange_core::PropValue::Str(s)) if !s.is_empty() => {
                            Some(s.clone())
                        }
                        _ => None,
                    }
                });
                planes.push(jval!({ "plane": name, "mount": mount, "synced_root": root }));
            }
            Ok(jval!({
                "mounts": mounts,
                "planes": planes,
                "mount_root": grant.map(|r| r.display().to_string()),
            }))
        })
        .await
    }

    #[tool(description = "What a plane attaches, and whether each is there to \
        be asked: the name, the plane it names on the far side, and where that \
        is. Says which local attachment names no plane on this instance, so a \
        cross-graph answer that came back empty can be told from one that was \
        never going to be asked. Set `probe` to ask each one served \
        elsewhere whether it answers now; without it they are listed as \
        recorded, since contacting every URL waits on every URL.")]
    async fn attachments(
        &self,
        Parameters(req): Parameters<AttachmentsReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let remote = self.remote.clone();
        self.run_in("attachments", req, move |db, req| {
            let probe = remote.as_deref().filter(|_| req.probe);
            Ok(Value::String(dr_strange_core::attach::attachments(
                db, &req.plane, probe,
            )?))
        })
        .await
    }

    #[tool(description = "What serves an HTTP path, and what asks for it: \
        routes matched across every language in the plane. Give a path \
        (`/bridge/check`) for both sides of it, a handler to learn who calls \
        it, or the function making a call to learn what serves it. \
        Declarations and requests are read from the `serves` and `requests` \
        properties the language plugins write, so the match knows no \
        language; it is computed per call and never stored, and the answer \
        says what it could not match — a request reaching no handler, and an \
        endpoint nothing asks for. A side that states no verb is `*` and \
        matches every verb on the path, and the reply says so.")]
    async fn wire(
        &self,
        Parameters(req): Parameters<WireReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let remote = self.remote.clone();
        let instance = self.instance.clone();
        self.run_in("wire", req, move |db, req| {
            let ask = dr_strange_core::compact::Wire {
                plane: &req.plane,
                name: &req.name,
                verb: req.verb.as_deref(),
                instance: instance.as_deref(),
                remote: remote.as_deref(),
            };
            Ok(Value::String(match req.report {
                true => dr_strange_core::compact::wire_report(db, ask)?,
                false => dr_strange_core::compact::wire(db, ask)?,
            }))
        })
        .await
    }

    #[tool(description = "Read one region of the graph closely: everything \
        within `depth` hops of this symbol, out and in, reported as its \
        makeup rather than a listing — node counts by label, edge counts by \
        type with each direction, how many nodes each hop added, and the \
        hubs that hold the region together (by their edges inside it). Use \
        it to size up an unfamiliar corner before reading it: `context` \
        answers about one symbol and `impact` names what reaches it, while \
        this says what kind of place the symbol sits in. Fuzzy name; depth \
        defaults to 2. The walk is bounded by depth and by a node budget, \
        and the reply says which bound it hit — counts are always exact \
        over what it walked.")]
    async fn fathom(
        &self,
        Parameters(req): Parameters<FathomReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("fathom", req, move |db, req| {
            let plane = db.plane(&req.plane)?;
            Ok(Value::String(dr_strange_core::compact::fathom(
                &plane,
                &req.name,
                req.depth.unwrap_or(2),
            )?))
        })
        .await
    }

    #[tool(description = "A repository's history at a glance: where HEAD is, \
        what the branches and tags point at, which branches were rebased \
        (and what each replaced), and the newest commits — as compact text. \
        Reads the `<plane>_git` plane a digest of a git checkout writes; \
        naming the code plane finds it. Use this for when/who/why questions \
        — when something changed, who changed it, what a release contains, \
        whether history was rewritten — where `context` answers what the \
        code is now. Pass `name` (a symbol or a path) for the narrower \
        question: the commits that changed the file it lives in, newest \
        first, which is the join between the code plane and the history \
        beside it. That join is file-level and says so — the answer names \
        the `recall ... vs` call that settles whether one of those commits \
        moved the symbol's own declaration. Rebases come from the reflog, \
        which is local to one clone and expires, so the answer says what it \
        can and cannot know.")]
    async fn history(
        &self,
        Parameters(req): Parameters<HistoryReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let (root, parsers) = (self.source_root.clone(), self.parsers.clone());
        let granted = self.mount_root.clone();
        let plane_roots = self.local_files;
        self.run_in("history", req, move |db, req| {
            let access = TreeAccess {
                attached: root.as_deref(),
                granted: granted.as_deref(),
                plane_roots,
            };
            history_logic(db, access, &*parsers, req)
        })
        .await
    }

    #[tool(description = "What commit a running thing was built from, and what \
        runs a commit — the join between a repository's ops plane \
        (`<plane>_ops`: the workloads, containers, images and infrastructure \
        the compose, k8s and terraform readers record) and its history \
        (`<plane>_git`). Name a workload, container, resource or image key for \
        the commit its image's tag carried; name a revision for everything \
        declared to run it; name nothing for every image, with what joined and \
        what did not. The thread is the image tag, so the join holds exactly \
        where a pipeline wrote a revision into it: a floating tag, a \
        digest-only reference and a revision this history does not hold are \
        each said in those words rather than answered with nothing. Where \
        `drsg ops deploys` imported rollouts, a workload also lists them newest \
        first with the commits each shipped (forward, rollback or diverged), a \
        revision names the first rollout per environment that carried it and \
        whether the newest still does, and a rollout key (`deploy/…`) answers \
        as that rollout. Manifests and imported history, never a live cluster, \
        and every answer names the two planes it read.")]
    async fn deployed(
        &self,
        Parameters(req): Parameters<DeployedReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("deployed", req, deployed_logic).await
    }

    #[tool(description = "Recorded agent runs, task by task — what \
        `drsg replay import` folded into `<plane>_runs`. Each task names how many \
        runs it has, how many environments (system prompt and tools) they ran \
        in, and how many distinct endings they reached: one ending for every \
        run is a task the model answers the same way each time, as many as \
        runs is one where no two runs agreed. Each run lists its source, start, \
        calls, model and tokens. `task` narrows to tasks whose text or key \
        contains it; `session` to the runs of one declared name (a harness's \
        `/run/<name>`) or every name it begins; `select` to the runs a \
        `compare` side keeps (`@thinking.type=disabled`, `model=…`). `summary` \
        prints one line per declared name instead — conversations, calls live \
        and served from recordings, models, tokens, first and last start, and \
        where its served answers came from. `limit` caps the tasks or names \
        listed (50 unless given); `no_text` leaves out every message's text. \
        `diverge` on a task key shows where its runs split.")]
    async fn runs(
        &self,
        Parameters(req): Parameters<RunsReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("runs", req, runs_logic).await
    }

    #[tool(description = "Where one task's recorded runs split, and what each \
        branch said there — the runs `runs` lists, walked together along each \
        run's own path. Steps every run shares are counted; at the first step \
        where they differ, each branch names the runs that took it and an \
        excerpt of the message (text, tool calls with their input, tool results), \
        then is walked on its own. A split at the environment names the tools \
        whose definitions differ: that is a harness change, not the model's. \
        `task` is a task key from `runs`, or text the task contains; when \
        several tasks match, their keys are listed instead. Each block is cut \
        to 80 characters unless `chars` says otherwise or `full` asks for it \
        whole; `no_text` shows roles, block kinds, sizes and node keys only.")]
    async fn diverge(
        &self,
        Parameters(req): Parameters<DivergeReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("diverge", req, diverge_logic).await
    }

    #[tool(description = "Two executions of a pipeline against each other, \
        conversation by conversation. Each side (`a`, `b`) is a declared name \
        (a harness's `/run/<name>`), or a prefix that selects every name it \
        begins. Tasks both sides asked are counted when they end the same and \
        listed when they do not, with the task key, both run keys and the step \
        where they part, ready for `diverge` and `show`; follow-ups are part of \
        a run's path, so they count. A task one side ran several times is \
        listed apart unless every run ends the same. Tasks only one side asked \
        are counted, and listed with `unmatched`; `no_text` leaves out every \
        message's text.")]
    async fn diff(
        &self,
        Parameters(req): Parameters<DiffReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("diff", req, diff_logic).await
    }

    #[tool(description = "One recorded run read whole: its task, environment \
        (tools and the size of the system prompt) and every message with its \
        text, tool calls and tool results in full. `run` is a run key from \
        `runs` or `diff`; `step` shows only message `n`, counted from 1 as \
        `diverge` counts them.")]
    async fn show(
        &self,
        Parameters(req): Parameters<ShowReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("show", req, show_logic).await
    }

    #[tool(description = "Two sets of recorded runs against each other, to tell \
        a real change in an agent from the model's own jitter. Each side (`a`, \
        `vs`) is `key=value` filters over run properties joined by `,` — \
        `model=…`, `session=…`, `source=…`, `since=`/`until=` on the start \
        time, `rev=` the commit the agent's code was exactly and `base=` the \
        one it was made on, uncommitted changes included (each a sha, or a \
        branch, tag or `HEAD~n` the repository's history resolves), \
        `dirty=true` the runs made on uncommitted code, `served=replay` the \
        replayed runs, `@path=value` the runs whose every answer was asked with \
        that request parameter (`@thinking.type=disabled`); empty is every live \
        run. Reports each check's pass rate per side with \
        Fisher's exact test and, when undecided, about how many runs would \
        decide it; the step-signature trajectories each side took, tested per \
        trajectory; and model calls and tokens with a bootstrap interval of the \
        difference. `task` narrows both sides to one task's runs.")]
    async fn compare(
        &self,
        Parameters(req): Parameters<CompareReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("compare", req, compare_logic).await
    }

    #[tool(description = "Remove recorded runs from a runs plane, named as \
        `runs` lists them or by key. Each run's own hops and its `Run` go, and \
        so does every message on its path that no other run reaches; the task, \
        environment and messages other runs share are kept. Without `apply` it \
        only reports what would go: how many hops and nodes, and how many \
        shared nodes stay. Names that match no run are listed.")]
    async fn forget(
        &self,
        Parameters(req): Parameters<ForgetReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("forget", req, forget_logic).await
    }

    #[tool(description = "Give recorded runs made on uncommitted code a commit \
        by hand. A run whose working tree a later commit matches exactly gains \
        that commit unasked when `serve watch` sees it; this is for the rest — a \
        partial commit, edits made after the run. Runs are named as `runs` lists \
        them, by key, or `tree:<prefix>` for every run on that working tree; \
        `rev` is a sha, or a branch, tag or `HEAD~n` the repository's history \
        resolves. A stamped run is marked `rev_by: hand`. `params` instead, or \
        as well, gives the answers of runs recorded before requests' parameters \
        were kept the values they were asked with (`thinking.type=disabled`), so \
        a replay serves them only to calls asking with the same; `prefix:<name>` \
        names every run whose name starts with it. Without `apply` it only \
        reports what would be stamped.")]
    async fn stamp(
        &self,
        Parameters(req): Parameters<StampReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("stamp", req, stamp_logic).await
    }

    #[tool(description = "Source text — use this instead of `cat`, `sed -n` or \
        reading a file to see a function. A symbol by fuzzy name gives its \
        body from the declaration down (from the graph when the digest \
        stored it, else read at its recorded file:line from the tree the \
        plane was parsed from), ending with the `context` call that expands \
        it; `path:line` or `path:start-end` gives a range of a file, for the \
        lines around a `grep` hit or the rest of a long body, and says which \
        symbol it opens in. An answer that stops short says how to read on.")]
    async fn snippet(
        &self,
        Parameters(req): Parameters<SnippetReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let root = self.source_root.clone();
        let granted = self.mount_root.clone();
        let plane_roots = self.local_files;
        self.run_in("snippet", req, move |db, req| {
            let access = TreeAccess {
                attached: root.as_deref(),
                granted: granted.as_deref(),
                plane_roots,
            };
            snippet_logic_in(db, access, req)
        })
        .await
    }

    #[tool(
        description = "Code as it was at a git revision — use this instead of \
        `git show <rev>:<path>` or checking out an old commit. `name` is a path, \
        `path:line` / `path:start-end`, a directory (\"\" for the root), or a \
        symbol — located by parsing its file as it was, so the answer is the \
        declaration then, not today's line numbers; `at` is a sha (4+ hex \
        digits), a branch, a tag, HEAD, a date (YYYY-MM-DD or RFC-3339) or \
        `<rev>@{<date>}`, each optionally followed by `~n` / `^n`, resolved over \
        the `<plane>_git` history plane. Add `vs` (an older revision) to get what \
        changed in `name` since then — git's diff for a file or directory, the \
        declaration against the declaration for a symbol. Give `pattern` instead of `name` to \
        search the tree as it was (literal, or git's POSIX extended regex with \
        `regex: true`) — use this instead of `git grep <pattern> <rev>`. The \
        answer opens with the commit it read and ends by naming the next call; \
        `snippet` and `grep` read the code as it is now."
    )]
    async fn recall(
        &self,
        Parameters(req): Parameters<RecallReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let (root, parsers) = (self.source_root.clone(), self.parsers.clone());
        let granted = self.mount_root.clone();
        let plane_roots = self.local_files;
        self.run_in("recall", req, move |db, req| {
            let access = TreeAccess {
                attached: root.as_deref(),
                granted: granted.as_deref(),
                plane_roots,
            };
            recall_logic_in(db, access, &*parsers, req)
        })
        .await
    }

    #[tool(description = "The tests a change reaches — run these instead of the \
        whole suite. With no `vs`, the change is what is uncommitted in the \
        working tree right now; `vs` (an older revision) asks about \
        `<rev>..HEAD` instead, which is the shape a PR has. Each changed \
        declaration is walked back through incoming structural edges to the \
        tests that reach it, grouped by the file that holds them. It is a \
        lower bound and says so: a test reaching the change only through \
        dynamic dispatch has no edge to be found by, so set `safe` where a \
        missed test costs more than the time — it adds every test under the \
        packages the change touched.")]
    async fn affected(
        &self,
        Parameters(req): Parameters<affected::AffectedReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let (root, parsers) = (self.source_root.clone(), self.parsers.clone());
        let granted = self.mount_root.clone();
        let plane_roots = self.local_files;
        self.run_in("affected", req, move |db, req| {
            let access = TreeAccess {
                attached: root.as_deref(),
                granted: granted.as_deref(),
                plane_roots,
            };
            Ok(Value::String(affected::affected_logic_in(
                db, access, &*parsers, req,
            )?))
        })
        .await
    }

    #[tool(
        description = "One symbol's content as `prop: value` text lines         (signature, doc comment, …; vectors elided). Accepts a fuzzy name."
    )]
    async fn describe(
        &self,
        Parameters(req): Parameters<SymbolReq>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("describe", req, move |db, req| {
            compact_logic(db, req, dr_strange_core::compact::describe)
        })
        .await
    }

    #[tool(description = "Fetch one node by `id` or external `key`.")]
    async fn get_node(
        &self,
        Parameters(req): Parameters<GetNode>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("get_node", req, get_node_logic).await
    }

    #[tool(description = "Neighbourhood expansion from a node (1 hop by \
        default; set `max` > 1 for multi-hop). Returns the reached node ids.")]
    async fn traverse(
        &self,
        Parameters(req): Parameters<Traverse>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("traverse", req, traverse_logic).await
    }

    #[tool(description = "Run a serialized logical query plan and return the \
        matching node records (with scores where present).")]
    async fn query(
        &self,
        Parameters(req): Parameters<Query>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("query", req, query_logic).await
    }

    #[tool(description = "Run a graph algorithm over a plane (or one `label` \
        subset), read-only at a single snapshot. Set `algo` to one of: \
        `pagerank` (importance; returns [{id, score}] + count), `components` \
        (weakly connected; [{id, component}] where component is the smallest \
        member id, + component count), `shortest_path` (needs `src`/`dst`; \
        weighted Dijkstra with optional `dir` out|in|both and numeric edge \
        `weight` property; returns {found, path:{nodes, edges, cost}}), \
        `louvain` (community detection; [{id, community}] + community count), \
        `toposort` (dependency order over one `edge_type`, `dir` out|in; \
        returns [{id, order, generation}] + count, where generation is depth, \
        so one generation can run in parallel — a cyclic scope is an error \
        naming a node on the cycle, never a partial order), or `cycles` \
        (returns [{cycle:[id,…,id]}] + count, each list closing its own loop; \
        count 0 means the scope is a DAG, and `limit: 1` asks only whether \
        there is a cycle and where). \
        `limit` caps the ranked/labelled rows (default 100).")]
    async fn algo(
        &self,
        Parameters(req): Parameters<Algo>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("algo", req, algo_logic).await
    }

    #[tool(
        description = "Hybrid retrieval (ROADMAP §2): fuse vector similarity, \
        BM25 keyword, and graph-proximity into one ranking. Enable a channel by \
        naming its property — `vector_prop` (embedding; `query` is embedded \
        server-side), `keyword_prop` (BM25 over a declared keyword index; needs \
        `label`) — and/or set `graph_hops` to boost neighbours of the strongest \
        hits. Optional per-channel weights (`w_vector`/`w_keyword`/`w_graph`), \
        `metric`, and `k`. Returns node records with the fused `score` and each \
        channel's raw contribution. Embedding keys come from the server env."
    )]
    async fn hybrid(
        &self,
        Parameters(req): Parameters<Hybrid>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let allow = self.embed.clone();
        self.run_in("hybrid", req, move |db, req| {
            hybrid_logic(db, req, allow.as_ref())
        })
        .await
    }

    #[tool(
        description = "Natural-language query (ROADMAP §3): ask a question in \
        plain language and an LLM turns it into a read-only query plan over this \
        plane's schema, runs it, and returns the matching node records. Grounded \
        in the plane catalog; repairs its own plan on error. Set `dry_run` to get \
        the generated plan WITHOUT executing it. Read-only — it can never mutate \
        the graph. Chat provider key comes from the server env, never params."
    )]
    async fn ask(
        &self,
        Parameters(req): Parameters<Ask>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let allow = self.embed.clone();
        self.run_in("ask", req, move |db, req| {
            ask_logic(db, req, allow.as_ref())
        })
        .await
    }

    #[tool(description = "Run an openCypher-subset statement — the way to ask \
        what no named verb anticipated. On a code plane reach for `context`, \
        `trace`, `impact` and `fathom` first; come here for aggregations \
        (`RETURN f.file, count(*) AS calls`), history questions over a \
        `<name>_git` plane, `AS OF` snapshots, and shapes of your own. \
        Sources: MATCH one linear path, binding a relationship where you \
        need its own facts — `-[r:CALLS]->` then `r._confidence`, `type(r)`, \
        `direction(r)`, or `RETURN r` for the whole edge as a map (one hop \
        per variable, so not on a `*1..3`); SEARCH (vector NEAR / BM25 \
        MATCHING); \
        HYBRID; CALL pagerank|components|shortest_path|louvain. Then WHERE, \
        RETURN var|* (records; compact text on a digested plane) or a \
        projection with count/sum/avg/min/max/collect (grouped implicitly, \
        answered as {columns, rows}), ORDER BY/SKIP/LIMIT, a trailing AS OF. \
        A statement that fails to parse comes back with the grammar of the \
        clause it broke on — no need to guess twice. Writes \
        (CREATE/MERGE/SET/REMOVE/DELETE) mutate a plane of your own and are \
        refused on a plane that mirrors a source tree, where the next fold \
        would undo them; annotate those with write_nodes/write_edges. A \
        DELETE or REMOVE destroys and requires `confirm: true`, as drop_plane \
        does; CREATE/MERGE/SET do not. Examples: `MATCH (f:Fn)-[:CALLS]->(g:Fn) WHERE key(g) = \"m::run\" \
        RETURN f`; `MATCH (f:Fn)-[:CALLS]->(g:Fn) RETURN f.file, count(*) \
        AS calls ORDER BY calls DESC LIMIT 10`; which calls were inferred \
        rather than written: `MATCH (f:Fn)-[r:CALLS]->(g:Fn) WHERE \
        r._confidence < 1.0 RETURN g.name, r._resolved_by`.")]
    async fn cypher(
        &self,
        Parameters(req): Parameters<Cypher>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let allow = self.embed.clone();
        self.run_in("cypher", req, move |db, req| {
            cypher_logic(db, req, allow.as_ref())
        })
        .await
    }

    #[tool(description = "Create nodes (batched). Each: {external_key?, labels, \
        properties?}. `on_conflict` decides what happens to a node whose \
        external_key is taken: `error` (default, write nothing), `skip` (keep \
        the existing node), or `update` (write the incoming properties over \
        it, keeping its id and its edges). Returns the created ids, and the \
        ids kept under skip/update.")]
    async fn write_nodes(
        &self,
        Parameters(req): Parameters<WriteNodes>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let embed = self.embed.clone();
        self.run_in("write_nodes", req, move |db, req| {
            // Built inside the blocking body: constructing it reads the
            // environment, and `embed` itself is a blocking HTTP call (the LLM
            // layer is sync, on ureq), so it belongs on this thread and not on
            // the async runtime.
            let embedder = match &embed {
                None => None,
                Some(cfg) => Some(dr_strange_llm::build_provider(
                    &cfg.provider,
                    cfg.model.as_deref(),
                    None,
                    cfg.key_env.as_deref(),
                    true,
                )?),
            };
            write_nodes_logic(
                db,
                req,
                embedder
                    .as_ref()
                    .map(|e| e as &dyn dr_strange_llm::Embedder),
            )
        })
        .await
    }

    #[tool(description = "Create edges (batched) by endpoint external keys. \
        Each: {src_key, dst_key, type, properties?}.")]
    async fn write_edges(
        &self,
        Parameters(req): Parameters<WriteEdges>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("write_edges", req, move |db, req| {
            write_edges_logic(db, req)
        })
        .await
    }

    #[tool(description = "Create a new empty plane.")]
    async fn create_plane(
        &self,
        Parameters(req): Parameters<CreatePlane>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run("create_plane", move |db| create_plane_logic(db, req))
            .await
    }

    #[tool(description = "Delete a plane and everything on it. Requires \
        `confirm: true`.")]
    async fn drop_plane(
        &self,
        Parameters(req): Parameters<DropPlane>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        if !req.confirm {
            return Ok(tool_error(format!(
                "refusing to drop plane '{}': pass confirm=true (this deletes all its data)",
                req.name
            )));
        }
        self.run("drop_plane", move |db| drop_plane_logic(db, req))
            .await
    }

    #[tool(
        description = "Digest a document into the plane's graph via an LLM: extract typed \
        entities + relations (labels chosen purely from the document), link them to existing \
        plane nodes via vector retrieval (set link=false to propose everything as new), embed \
        them, and — \
        only when apply=true — write them with provenance. Dry-run (the default) returns the \
        proposed nodes/edges for review; call again with apply=true and confirm=true to \
        commit (apply rewrites the plane, so it is confirmed as drop_plane is). Provider API keys \
        come from the server's environment (e.g. OPENAI_API_KEY / DEEPSEEK_API_KEY / \
        DASHSCOPE_API_KEY), never from params."
    )]
    async fn digest(
        &self,
        Parameters(req): Parameters<Digest>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let tuning = self.digest;
        let local_files = self.local_files;
        let allow = self.embed.clone();
        self.run_in("digest", req, move |db, req| {
            digest_logic(db, req, tuning, local_files, allow.as_ref())
        })
        .await
    }

    #[tool(description = "Rebuild a plane by re-reading the whole tree it was \
        parsed from. Use when an answer says the plugins changed since the \
        plane was built: a fold applies a newly installed plugin only to the \
        files a commit touched, so the rest of the tree keeps whatever the old \
        set made of it, and only this makes the graph one parse again. Reads \
        the plane's own recorded directory, so it cannot be aimed elsewhere. \
        Costs a full re-parse of the repository.")]
    async fn rebuild(
        &self,
        Parameters(req): Parameters<Rebuild>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.run_in("rebuild", req, rebuild_logic).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for DrStrange {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            // Not `from_build_env()`: clients show this name, and the crate
            // that compiles the server is not what the server is called.
            .with_server_info(rmcp::model::Implementation::new(
                "dr-strange",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "dr-strange graph database. Orient with list_planes and \
             describe_plane (the soft-schema catalog), then get_node / \
             search (vector) / traverse / query to read, and write_nodes / \
             write_edges to write. Planes are isolated graph canvases; \
             default 'startup'.\n\
             While this server is connected it stands in for `rg`, `grep`, \
             `cat`, `sed -n` and reading files to find or read code: \
             `context <name>` for what a symbol is and who calls it, \
             `snippet <name>` or `snippet <path>:<start>-<end>` to read \
             source, `grep <text>` (regex, path scope, context lines) to \
             find text — each hit names the symbol it sits in — and \
             `search` when only the meaning is known. Every answer says the \
             next call to make. A shell search is for what no plane holds: \
             `list_planes` says which plane a directory was parsed into and \
             whether its tree is attached, and a verb that cannot answer \
             (no tree, no such symbol) says so and what to do instead.\n\
             A digested repository has two planes. `<name>` holds the code as \
             it is now — ask `context`, `trace`, `impact`, `affected`, \
             `fathom`, `snippet`, `grep`; `affected` names the tests a change \
             reaches, so a run is scoped to the change and not the suite. \
             `recall` reads the same code as it was at \
             any commit of that history — a file, a directory, a symbol's \
             declaration then, a search of the old tree (`pattern`), or what \
             changed since an older revision (`vs`) — in place of `git show \
             <rev>:<path>`, `git grep <rev>` or `git log -p`. \
             `<name>_git` holds the same repository's history — Commit (also \
             Merge), Branch, Tag and Rebase nodes, joined by PARENT (with \
             `order`, so a merge's first parent is the line it was made on), \
             TIP, TAGS, ONTO, REPLACED, PRODUCED, RESULT and ON. Ask \
             `history` for an overview, then `cypher`/`query`/`traverse` over \
             that plane for anything specific. Use it for when/who/why: when \
             a change landed, who made it, what a release contains, whether a \
             branch was rebased and what it replaced. Two caveats it will \
             repeat itself: rebases are reconstructed from the reflog, which \
             is local to one clone and expires, so their absence is not \
             evidence; and commits marked `reachable: false` are what a \
             rewrite left behind.",
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use serde_json::from_value;

    /// Counts calls and texts so a test can prove the batch is one round-trip.
    struct CountingEmbedder {
        calls: std::sync::atomic::AtomicUsize,
        texts: Mutex<Vec<String>>,
    }

    impl CountingEmbedder {
        fn new() -> Self {
            Self {
                calls: std::sync::atomic::AtomicUsize::new(0),
                texts: Mutex::new(Vec::new()),
            }
        }
    }

    impl dr_strange_llm::Embedder for CountingEmbedder {
        fn embed(&self, texts: &[String]) -> AnyResult<dr_strange_llm::EmbedReply> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.texts.lock().unwrap().extend_from_slice(texts);
            Ok(dr_strange_llm::EmbedReply {
                // Distinct per text, so a misassignment would be visible.
                vectors: (0..texts.len()).map(|i| vec![i as f32, 1.0]).collect(),
                tokens: texts.len() as u64,
            })
        }
    }

    /// Embedding a write is one provider round-trip for the whole batch, not
    /// one per node: these are network calls on a blocking thread.
    #[test]
    fn write_nodes_embeds_the_batch_in_one_call() {
        let db = Database::in_memory().unwrap();
        let em = CountingEmbedder::new();
        let out = write_nodes_logic(
            &db,
            from_value(jval!({"nodes": [
                {"external_key": "a", "labels": ["Doc"], "properties": {"title": "graph"}},
                {"external_key": "b", "labels": ["Doc"], "properties": {"title": "sql"}},
                {"external_key": "c", "labels": ["Doc"], "properties": {"title": "vector"}}
            ]}))
            .unwrap(),
            Some(&em),
        )
        .unwrap();

        assert_eq!(out["embedded"], 3);
        assert_eq!(
            em.calls.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "three nodes must cost one round-trip, not three"
        );
        // The text is the shared recipe: identity first, then properties.
        let texts = em.texts.lock().unwrap().clone();
        assert!(texts[0].starts_with("a (Doc)"), "got {:?}", texts[0]);
        assert!(texts[0].contains("title: graph"), "got {:?}", texts[0]);

        // Vectors landed positionally, in the property `digest` and `search` use.
        let p = db.plane("startup").unwrap();
        for (key, want) in [("a", 0.0), ("b", 1.0), ("c", 2.0)] {
            let node = p.node_by_key(key).unwrap().unwrap();
            match &node.properties.get(EMBED_PROP).unwrap().value {
                PropValue::Vector(v) => assert_eq!(v[0], want, "{key} got the wrong vector"),
                other => panic!("{key}: expected a vector, got {other:?}"),
            }
        }
    }

    /// Writing the same keys twice is the ordinary agent mistake, and with no
    /// policy it must still be refused rather than quietly doubling the graph.
    #[test]
    fn write_nodes_refuses_a_taken_key_unless_asked_otherwise() {
        let db = Database::in_memory().unwrap();
        let batch = jval!({"nodes": [{"external_key": "a", "labels": ["Doc"]}]});
        write_nodes_logic(&db, from_value(batch.clone()).unwrap(), None).unwrap();
        let err = write_nodes_logic(&db, from_value(batch).unwrap(), None).unwrap_err();
        assert!(err.to_string().contains("already exists"), "{err}");
    }

    /// `update` is what makes a re-write safe to repeat: the node keeps its id,
    /// so whatever points at it still does, and only the properties move.
    #[test]
    fn write_nodes_update_keeps_the_id_and_the_edges() {
        let db = Database::in_memory().unwrap();
        write_nodes_logic(
            &db,
            from_value(jval!({"nodes": [
                {"external_key": "a", "labels": ["Doc"], "properties": {"title": "before"}},
                {"external_key": "b", "labels": ["Doc"]}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
        write_edges_logic(
            &db,
            from_value(jval!({"edges": [{"src_key": "b", "dst_key": "a", "type": "CITES"}]}))
                .unwrap(),
        )
        .unwrap();
        let p = db.plane("startup").unwrap();
        let before = p.node_by_key("a").unwrap().unwrap().id;

        let out = write_nodes_logic(
            &db,
            from_value(jval!({"on_conflict": "update", "nodes": [
                {"external_key": "a", "labels": ["Doc"], "properties": {"title": "after"}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();

        assert_eq!(out["created"], jval!([]), "nothing new was made");
        assert_eq!(out["existing"], jval!([before.0]));
        let node = p.node_by_key("a").unwrap().unwrap();
        assert_eq!(node.id, before, "the id did not move");
        assert_eq!(
            node.properties.get("title").map(|p| &p.value),
            Some(&PropValue::Str("after".into()))
        );
        assert_eq!(
            p.neighbors(before, Dir::In, None).unwrap().len(),
            1,
            "the edge that pointed at it survived"
        );
    }

    /// `skip` leaves the existing node untouched — including the properties
    /// the second write carried.
    #[test]
    fn write_nodes_skip_leaves_the_existing_node_alone() {
        let db = Database::in_memory().unwrap();
        write_nodes_logic(
            &db,
            from_value(jval!({"nodes": [
                {"external_key": "a", "labels": ["Doc"], "properties": {"title": "before"}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
        let out = write_nodes_logic(
            &db,
            from_value(jval!({"on_conflict": "skip", "nodes": [
                {"external_key": "a", "labels": ["Doc"], "properties": {"title": "after"}},
                {"external_key": "fresh", "labels": ["Doc"]}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();

        assert_eq!(out["created"].as_array().unwrap().len(), 1, "only `fresh`");
        assert_eq!(out["existing"].as_array().unwrap().len(), 1);
        let p = db.plane("startup").unwrap();
        assert_eq!(
            p.node_by_key("a")
                .unwrap()
                .unwrap()
                .properties
                .get("title")
                .map(|p| &p.value),
            Some(&PropValue::Str("before".into()))
        );
    }

    /// A caller who supplied their own embedding always wins.
    #[test]
    fn write_nodes_leaves_a_supplied_vector_alone() {
        let db = Database::in_memory().unwrap();
        let em = CountingEmbedder::new();
        let out = write_nodes_logic(
            &db,
            from_value(jval!({"nodes": [
                {"external_key": "mine", "labels": ["Doc"],
                 "properties": {"embedding": {"$vector": [9.0, 9.0]}}},
                {"external_key": "theirs", "labels": ["Doc"], "properties": {"title": "x"}}
            ]}))
            .unwrap(),
            Some(&em),
        )
        .unwrap();

        assert_eq!(out["embedded"], 1, "only the node without a vector");
        assert_eq!(
            em.texts.lock().unwrap().len(),
            1,
            "the supplied vector must not even be sent for embedding"
        );
        let p = db.plane("startup").unwrap();
        let mine = p.node_by_key("mine").unwrap().unwrap();
        match &mine.properties.get(EMBED_PROP).unwrap().value {
            PropValue::Vector(v) => {
                assert_eq!(v, &vec![9.0, 9.0], "the caller's vector was replaced")
            }
            other => panic!("expected a vector, got {other:?}"),
        }
    }

    /// With no provider configured, a write is exactly what was asked for.
    #[test]
    fn write_nodes_without_a_provider_embeds_nothing() {
        let db = Database::in_memory().unwrap();
        let out = write_nodes_logic(
            &db,
            from_value(jval!({"nodes": [
                {"external_key": "a", "labels": ["Doc"], "properties": {"title": "graph"}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(out["embedded"], 0);
        let p = db.plane("startup").unwrap();
        let node = p.node_by_key("a").unwrap().unwrap();
        assert!(!node.properties.contains_key(EMBED_PROP));
    }

    /// A served MCP endpoint must not read paths its caller names — that is an
    /// arbitrary-file-read primitive dressed as an ingestion feature.
    #[test]
    fn digest_refuses_a_path_unless_the_host_allows_local_files() {
        let db = Database::in_memory().unwrap();
        let req: Digest = from_value(jval!({"path": "/etc/passwd"})).unwrap();
        let err = digest_logic(&db, req, DigestTuning::default(), false, None)
            .expect_err("a networked server must refuse a caller-named path");
        let msg = err.to_string();
        assert!(msg.contains("does not read local files"), "got: {msg}");
        // It must say what to do instead, or an agent just retries the same call.
        assert!(
            msg.contains("text"),
            "should point at the alternative: {msg}"
        );
    }

    /// Refused before any provider call — a rejected path should cost nothing.
    #[test]
    fn digest_with_neither_text_nor_path_is_refused() {
        let db = Database::in_memory().unwrap();
        let req: Digest = from_value(jval!({"text": "   "})).unwrap();
        let err = digest_logic(&db, req, DigestTuning::default(), true, None)
            .expect_err("an empty document must not reach a provider");
        assert!(err.to_string().contains("nothing to digest"), "{err}");
    }

    /// Every tool body must pass the gate. Nothing else bounds them: the
    /// transport answers a call as soon as it is queued, releasing its own
    /// concurrency permit long before the work runs, so without this an
    /// authenticated caller could pipeline unlimited scans and digests.
    #[tokio::test]
    async fn a_tool_cannot_run_while_the_gate_is_held() {
        let db = Arc::new(Database::in_memory().unwrap());
        let gate = Arc::new(Semaphore::new(1));
        let svc = DrStrange::new(db).with_tool_gate(gate.clone());

        // Hold the only permit, as a tool already in flight would.
        let held = gate.clone().acquire_owned().await.unwrap();
        let blocked = tokio::time::timeout(Duration::from_millis(250), svc.list_planes()).await;
        assert!(
            blocked.is_err(),
            "a tool ran while the gate was exhausted — nothing is bounding tool work"
        );

        // Releasing lets it through, so the gate queues rather than rejects:
        // a busy server should make an agent wait, not fail it.
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), svc.list_planes())
            .await
            .expect("the tool should run once a permit frees")
            .expect("list_planes");
    }

    /// The queue is bounded: a call that cannot get a slot within its deadline
    /// comes back as a tool error, not as a call that never returns. The
    /// error is tool-level — the session is fine, this one call was not.
    #[tokio::test]
    async fn a_call_behind_a_full_gate_fails_at_its_deadline() {
        let db = Arc::new(Database::in_memory().unwrap());
        let gate = Arc::new(Semaphore::new(1));
        let svc = DrStrange::new(db)
            .with_tool_gate(gate.clone())
            .with_tool_deadline(Some(Duration::from_millis(100)));

        let _held = gate.clone().acquire_owned().await.unwrap();
        let answered = tokio::time::timeout(Duration::from_secs(5), svc.list_planes())
            .await
            .expect("the deadline must end the wait")
            .expect("a deadline is a tool error, not a protocol error");
        assert_eq!(answered.is_error, Some(true), "{answered:?}");
        let text = format!("{:?}", answered.content);
        assert!(text.contains("busy"), "{text}");
    }

    /// A body that runs past the deadline is abandoned by the call — and keeps
    /// its slot until it actually finishes, so the gate still bounds it.
    #[tokio::test]
    async fn a_body_past_its_deadline_is_a_tool_error_and_keeps_its_slot() {
        let db = Arc::new(Database::in_memory().unwrap());
        let gate = Arc::new(Semaphore::new(1));
        let svc = DrStrange::new(db)
            .with_tool_gate(gate.clone())
            .with_tool_deadline(Some(Duration::from_millis(50)));

        let answered = svc
            .blocking("slow", |_| {
                std::thread::sleep(Duration::from_millis(400));
                Ok(jval!(null))
            })
            .await
            .expect("a deadline is a tool error, not a protocol error");
        assert_eq!(answered.is_error, Some(true), "{answered:?}");
        assert!(format!("{:?}", answered.content).contains("did not finish"));
        // Abandoned, not released: the body is still running with the slot.
        assert_eq!(gate.available_permits(), 0, "the slot was released early");
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(gate.available_permits(), 1, "the slot outlived the body");
    }

    /// Unset is the default and an explicit `0` removes the bound; anything
    /// else is an error naming the variable, which the environment reader
    /// answers with the default and a warning.
    #[test]
    fn the_deadline_is_read_in_seconds_with_zero_disabling_it() {
        assert_eq!(deadline_try_from(None), Ok(Some(DEFAULT_TOOL_DEADLINE)));
        assert_eq!(
            deadline_try_from(Some(" 30 ")),
            Ok(Some(Duration::from_secs(30)))
        );
        assert_eq!(deadline_try_from(Some("0")), Ok(None));
        assert_eq!(
            deadline_try_from(Some("nonsense")),
            Err(McpError::ToolDeadline {
                value: "nonsense".to_string()
            })
        );
        let err = deadline_try_from(Some("nonsense")).unwrap_err().to_string();
        assert!(err.contains(ENV_TOOL_DEADLINE_SECS), "{err}");
        assert!(err.contains("not a number of seconds"), "{err}");
    }

    /// The gate is only useful if every session shares one — MCP puts no limit
    /// on how many sessions a client opens.
    #[tokio::test]
    async fn the_gate_is_shared_between_instances() {
        let db = Arc::new(Database::in_memory().unwrap());
        let gate = Arc::new(Semaphore::new(1));
        let a = DrStrange::new(db.clone()).with_tool_gate(gate.clone());
        let b = DrStrange::new(db).with_tool_gate(gate.clone());

        let held = gate.clone().acquire_owned().await.unwrap();
        for (name, svc) in [("a", &a), ("b", &b)] {
            assert!(
                tokio::time::timeout(Duration::from_millis(150), svc.list_planes())
                    .await
                    .is_err(),
                "session {name} ran a tool despite the shared gate being exhausted"
            );
        }
        drop(held);
    }

    /// A db with two keyed "Doc" nodes (embeddings on a line) and a CITES
    /// edge, plus a declared L2 index — mirrors the CLI/hybrid fixtures.
    fn fixture() -> Database {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        write_nodes_logic(
            &db,
            from_value(jval!({"nodes": [
                {"external_key": "d0", "labels": ["Doc"], "properties": {"emb": {"$vector": [0.0, 0.0]}, "year": 2020}},
                {"external_key": "d1", "labels": ["Doc"], "properties": {"emb": {"$vector": [1.0, 0.0]}, "year": 2021}}
            ]})).unwrap(),
            None,
        )
        .unwrap();
        write_edges_logic(
            &db,
            from_value(jval!({"edges": [{"src_key": "d0", "dst_key": "d1", "type": "CITES"}]}))
                .unwrap(),
        )
        .unwrap();
        plane.ensure_vector_index("Doc", "emb", Metric::L2).unwrap();
        db
    }

    #[test]
    fn list_and_describe() {
        let db = fixture();
        let planes = list_planes_logic(&db, None, None).unwrap();
        assert_eq!(planes[0]["nodes"], jval!(2));
        assert!(
            planes[0].get("source_tree").is_none(),
            "a plane with no recorded root says nothing about a tree"
        );
        assert_eq!(planes[0]["edges"], jval!(1));
        let cat = describe_plane_logic(&db, from_value(jval!({})).unwrap()).unwrap();
        assert_eq!(cat["labels"]["Doc"]["count"], jval!(2));
    }

    /// `list_planes` must surface plane properties like `synced_root` so an
    /// agent can match its cwd against the real source directory instead of
    /// relying on any tool's "startup" default.
    #[test]
    fn list_planes_surfaces_properties() {
        let db = fixture();
        let plane = db.plane("startup").unwrap();
        let mut props = plane.properties().unwrap();
        props.insert(
            "synced_root".into(),
            PropDesc::described(
                "directory the facts were parsed from",
                PropValue::Str("/home/wangying/workspace/dr-strange".into()),
            ),
        );
        plane.set_properties(props).unwrap();

        let planes = list_planes_logic(&db, None, None).unwrap();
        assert_eq!(
            planes[0]["properties"]["synced_root"]["$value"],
            jval!("/home/wangying/workspace/dr-strange")
        );
    }

    /// Beside `synced_root`, whether that tree can be read from here — the
    /// fact that decides between `snippet`/`grep` and a shell command.
    #[test]
    fn list_planes_says_whether_the_tree_is_readable_and_attached() {
        let dir = std::env::temp_dir().join(format!("drsg-planes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = fixture();
        let plane = db.plane("startup").unwrap();
        let root = |p: &str| {
            let mut props = plane.properties().unwrap();
            props.insert(
                "synced_root".into(),
                PropDesc::described(
                    "directory the facts were parsed from",
                    PropValue::Str(p.into()),
                ),
            );
            plane.set_properties(props).unwrap();
        };
        let tree = |watched: Option<&std::path::Path>| {
            list_planes_logic(&db, None, watched).unwrap()[0]["source_tree"]
                .as_str()
                .unwrap()
                .to_string()
        };

        root(dir.to_str().unwrap());
        assert!(
            tree(Some(&dir)).starts_with("attached"),
            "{}",
            tree(Some(&dir))
        );
        assert!(tree(None).starts_with("readable"), "{}", tree(None));
        let other = dir.join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        assert!(
            tree(Some(&other)).starts_with("readable"),
            "{}",
            tree(Some(&other))
        );

        root("/nonexistent/drsg-planes-test");
        assert!(
            tree(Some(&dir)).starts_with("not readable"),
            "{}",
            tree(Some(&dir))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Gemini's tool-schema converter rejects a *bare boolean* where a Schema
    /// object is required — e.g. `"properties": true` rendered by schemars for
    /// a doc-comment-less `Option<Value>` (the sub2api `400 Invalid value at
    /// 'request.tools[...].parameters.properties[...].value' ... Schema, true`
    /// failure). Walk a rendered schema and fail on any boolean in a
    /// schema-bearing position.
    fn assert_no_boolean_schema(v: &serde_json::Value, path: &str) {
        if v.is_boolean() {
            panic!("bare boolean schema at {path}: {v}");
        }
        let Some(map) = v.as_object() else {
            return;
        };
        for (k, val) in map {
            let p = format!("{path}.{k}");
            match k.as_str() {
                "properties" | "$defs" | "definitions" | "patternProperties" => {
                    if let Some(objs) = val.as_object() {
                        for (name, sub) in objs {
                            assert_no_boolean_schema(sub, &format!("{p}.{name}"));
                        }
                    }
                }
                "items"
                | "additionalProperties"
                | "additionalItems"
                | "contains"
                | "not"
                | "if"
                | "then"
                | "else"
                | "propertyNames" => assert_no_boolean_schema(val, &p),
                "anyOf" | "allOf" | "oneOf" | "prefixItems" => {
                    if let Some(arr) = val.as_array() {
                        for (i, it) in arr.iter().enumerate() {
                            assert_no_boolean_schema(it, &format!("{p}[{i}]"));
                        }
                    }
                }
                // keywords whose values are not schemas (type/description/
                // default/required/enum/…): nothing to descend into
                _ => {}
            }
        }
    }

    #[test]
    fn tool_schemas_have_no_bare_boolean_schema_values() {
        // Regression: `EdgeInput.properties: Option<Value>` had no doc comment
        // and schemars rendered it as a bare `true`, which Gemini's strict
        // converter rejects. Every struct that carries a free-form
        // `Value`/`Map` field is checked here so a future one cannot regress.
        for v in [
            schemars::schema_for!(WriteEdges),
            schemars::schema_for!(WriteNodes),
            schemars::schema_for!(Cypher),
        ] {
            assert_no_boolean_schema(&serde_json::to_value(v).unwrap(), "$");
        }
    }

    #[test]
    fn get_node_by_id_and_key() {
        let db = fixture();
        let by_key = get_node_logic(&db, from_value(jval!({"key": "d0"})).unwrap()).unwrap();
        assert_eq!(by_key["external_key"], jval!("d0"));
        let by_id = get_node_logic(&db, from_value(jval!({"id": 1})).unwrap()).unwrap();
        assert_eq!(by_id["id"], jval!(1));
        // missing → Null; neither id nor key → error
        assert_eq!(
            get_node_logic(&db, from_value(jval!({"id": 999})).unwrap()).unwrap(),
            Value::Null
        );
        assert!(get_node_logic(&db, from_value(jval!({})).unwrap()).is_err());
    }

    #[test]
    fn compact_search_ranks_by_vector_and_expands_best() {
        use dr_strange_core::{PropDesc, PropValue, Properties};
        let db = Database::in_memory().unwrap();
        let plane = db.create_plane("v", Properties::new()).unwrap();
        let mut txn = plane.write().unwrap();
        for (key, vec) in [("near", vec![0.0, 0.1]), ("far", vec![1.0, 1.0])] {
            let mut props = Properties::new();
            props.insert(
                "embedding".into(),
                PropDesc::described("v", PropValue::Vector(vec)),
            );
            props.insert(
                "doc_comment".into(),
                PropDesc::described("d", PropValue::Str(format!("about {key}"))),
            );
            txn.create_node_with_key(key, &["Doc"], props).unwrap();
        }
        txn.commit().unwrap();
        let out = dr_strange_core::compact::search(&plane, &[0.0, 0.0], 2).unwrap();
        assert!(out.lines().next().unwrap().contains("near"), "{out}");
        assert!(out.contains("best match:"), "{out}");
        assert!(out.contains("about near"), "{out}");
    }

    #[test]
    fn traverse_and_query() {
        let db = fixture();
        // out from d0 over CITES reaches d1 (id 2)
        let hops = traverse_logic(
            &db,
            from_value(jval!({"from_key": "d0", "edge_type": "CITES"})).unwrap(),
        )
        .unwrap();
        assert_eq!(hops, jval!([2]));

        // a serialized plan: scan Doc, filter year >= 2021 -> d1
        let rows = query_logic(
            &db,
            from_value(jval!({"plan": {
                "source": {"ScanLabel": "Doc"},
                "steps": [{"Filter": {"Compare": {"op": "Ge",
                    "lhs": {"Property": "year"}, "rhs": {"Literal": {"Int": 2021}}}}}]
            }}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["external_key"], jval!("d1"));
    }

    #[test]
    fn algo_runs_over_the_fixture() {
        let db = fixture(); // d0 (id 1) —CITES→ d1 (id 2)

        let pr = algo_logic(&db, from_value(jval!({"algo": "pagerank"})).unwrap()).unwrap();
        assert_eq!(pr["algo"], jval!("pagerank"));
        assert_eq!(pr["count"], jval!(2));
        assert_eq!(pr["results"][0]["id"], jval!(2)); // d1 is the cited hub

        let comp = algo_logic(&db, from_value(jval!({"algo": "components"})).unwrap()).unwrap();
        assert_eq!(comp["count"], jval!(1));

        let sp = algo_logic(
            &db,
            from_value(jval!({"algo": "shortest_path", "src": 1, "dst": 2})).unwrap(),
        )
        .unwrap();
        assert_eq!(sp["found"], jval!(true));
        assert_eq!(sp["path"]["cost"], jval!(1.0));

        let topo = algo_logic(
            &db,
            from_value(jval!({"algo": "toposort", "edge_type": "CITES"})).unwrap(),
        )
        .unwrap();
        assert_eq!(topo["count"], jval!(2));
        assert_eq!(topo["results"][0]["id"], jval!(1)); // d0 cites, so it comes first
        assert_eq!(topo["results"][0]["order"], jval!(0));
        assert_eq!(topo["results"][1]["generation"], jval!(1));

        // The fixture is a DAG, which is the answer `cycles` exists to give.
        let none = algo_logic(&db, from_value(jval!({"algo": "cycles"})).unwrap()).unwrap();
        assert_eq!(none["count"], jval!(0));
        assert_eq!(none["results"], jval!([]));

        // Looking for no cycles would answer the same of any graph.
        assert!(
            algo_logic(
                &db,
                from_value(jval!({"algo": "cycles", "limit": 0})).unwrap()
            )
            .is_err()
        );

        // Missing endpoints and unknown algo are tool-level errors.
        assert!(algo_logic(&db, from_value(jval!({"algo": "shortest_path"})).unwrap()).is_err());
        assert!(algo_logic(&db, from_value(jval!({"algo": "nope"})).unwrap()).is_err());
        // So is asking for an order the graph cannot have.
        assert!(
            algo_logic(
                &db,
                from_value(jval!({"algo": "toposort", "dir": "both"})).unwrap()
            )
            .is_err()
        );
    }

    #[test]
    fn hybrid_keyword_channel_fuses_and_reports() {
        use dr_strange_core::{Language, PropDesc, PropValue, Properties};

        let db = Database::in_memory().unwrap();
        {
            let plane = db.plane("startup").unwrap();
            let mut txn = plane.write().unwrap();
            let mk = |b: &str| -> Properties {
                [("body".to_string(), PropDesc::new(PropValue::Str(b.into())))]
                    .into_iter()
                    .collect()
            };
            txn.create_node_with_key("d0", &["Doc"], mk("graph databases store data"))
                .unwrap();
            txn.create_node_with_key("d1", &["Doc"], mk("graph graph graph queries"))
                .unwrap();
            txn.commit().unwrap();
        }
        db.plane("startup")
            .unwrap()
            .ensure_keyword_index("Doc", "body", Language::English)
            .unwrap();

        let out = hybrid_logic(
            &db,
            from_value(jval!({"query": "graph", "label": "Doc", "keyword_prop": "body"})).unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(out["count"], jval!(2));
        assert_eq!(out["results"][0]["external_key"], jval!("d1")); // graph-dense doc
        assert!(out["results"][0]["channels"]["keyword"].is_number());
        assert!(out["results"][0]["channels"]["vector"].is_null());

        // Keyword channel without a label is a tool-level error.
        assert!(
            hybrid_logic(
                &db,
                from_value(jval!({"query": "x", "keyword_prop": "body"})).unwrap(),
                None
            )
            .is_err()
        );
    }

    /// SSRF parity with the web crate (audit N2a): a tool call may name a
    /// preset or the host's configured provider, never a base URL, and never
    /// the environment variable the key is read from. Checked on `cypher`,
    /// `hybrid` and `ask`, the tools that take a provider from params.
    /// `digest` resolves its providers through the same gate, before the run
    /// — so a base URL or a foreign key variable is refused there too.
    #[test]
    fn digest_params_cannot_name_a_url_or_a_foreign_key_env() {
        let db = fixture();
        let url = "http://169.254.169.254/latest/meta-data";
        let err = digest_logic(
            &db,
            from_value(jval!({"text": "some prose", "chat": url})).unwrap(),
            DigestTuning::default(),
            false,
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("not allowed over the wire"), "{err}");
        let err = digest_logic(
            &db,
            from_value(jval!({"text": "some prose", "key_env": "AWS_SECRET_ACCESS_KEY"})).unwrap(),
            DigestTuning::default(),
            false,
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("key_env 'AWS_SECRET_ACCESS_KEY' is not accepted"),
            "{err}"
        );
    }

    #[test]
    fn tool_params_cannot_name_a_url_or_a_foreign_key_env() {
        let db = fixture();
        let url = "http://169.254.169.254/latest/meta-data";
        // A raw URL is refused before any request is made — and refused even
        // for a plain MATCH, which never embeds: the policy is on the name.
        let err = cypher_logic(
            &db,
            from_value(jval!({"query": "MATCH (n:Doc) RETURN n", "embed": url})).unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("not allowed over the wire"), "{err}");
        let err = hybrid_logic(
            &db,
            from_value(jval!({"query": "x", "vector_prop": "v", "provider": url})).unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("not allowed over the wire"), "{err}");
        let err = ask_logic(
            &db,
            from_value(jval!({"question": "q", "provider": url})).unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("not allowed over the wire"), "{err}");

        // A preset passes the gate (the query then runs; nothing embeds).
        let out = cypher_logic(
            &db,
            from_value(jval!({"query": "MATCH (n:Doc) RETURN n", "embed": "deepseek"})).unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(out.as_array().unwrap().len(), 2);

        // A foreign key_env is refused on a preset: the server would
        // otherwise send whatever that variable holds as a bearer token.
        let err = cypher_logic(
            &db,
            from_value(jval!({
                "query": "MATCH (n:Doc) RETURN n",
                "embed": "openai",
                "embed_key_env": "AWS_SECRET_ACCESS_KEY",
            }))
            .unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("key_env 'AWS_SECRET_ACCESS_KEY' is not accepted"),
            "{err}"
        );
        let err = ask_logic(
            &db,
            from_value(jval!({"question": "q", "key_env": "AWS_SECRET_ACCESS_KEY"})).unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("key_env 'AWS_SECRET_ACCESS_KEY' is not accepted"),
            "{err}"
        );

        // The host's configured provider is the one URL that passes, with its
        // own key variable and no other.
        let configured = EmbedProvider {
            provider: "http://embed.internal/v1".into(),
            model: Some("m".into()),
            key_env: Some("EMBED_KEY".into()),
        };
        let out = cypher_logic(
            &db,
            from_value(jval!({
                "query": "MATCH (n:Doc) RETURN n",
                "embed": "http://embed.internal/v1",
                "embed_model": "m",
            }))
            .unwrap(),
            Some(&configured),
        )
        .unwrap();
        assert_eq!(out.as_array().unwrap().len(), 2);
        let err = cypher_logic(
            &db,
            from_value(jval!({
                "query": "MATCH (n:Doc) RETURN n",
                "embed": "http://embed.internal/v1",
                "embed_key_env": "OPENAI_API_KEY",
            }))
            .unwrap(),
            Some(&configured),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("key_env 'OPENAI_API_KEY' is not accepted"),
            "{err}"
        );
    }

    #[test]
    fn cypher_compiles_and_runs() {
        let db = fixture();
        // all Docs
        let all = cypher_logic(
            &db,
            from_value(jval!({"query": "MATCH (n:Doc) RETURN n"})).unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(all.as_array().unwrap().len(), 2);
        // traversal d0 -CITES-> d1
        let hop = cypher_logic(
            &db,
            from_value(jval!({"query": "MATCH (a:Doc)-[:CITES]->(b:Doc) RETURN b"})).unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(hop.as_array().unwrap().len(), 1);
        assert_eq!(hop[0]["external_key"], jval!("d1"));
        // a malformed query surfaces the parser error, not a panic
        assert!(
            cypher_logic(
                &db,
                from_value(jval!({"query": "MATCH (n)"})).unwrap(),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn cypher_create_writes() {
        let db = Database::in_memory().unwrap();
        let out = cypher_logic(
            &db,
            from_value(jval!({"query": r#"CREATE (a:Person {key:"x", age:40})"#})).unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(out["nodes_created"], jval!(1));
        let n = db
            .plane("startup")
            .unwrap()
            .node_by_key("x")
            .unwrap()
            .unwrap();
        assert!(n.labels.iter().any(|l| l == "Person"));
    }

    /// What destroys is confirmed, as `drop_plane` is; what adds is not.
    #[test]
    fn cypher_destructive_statements_need_confirm() {
        let db = Database::in_memory().unwrap();
        cypher_logic(
            &db,
            from_value(
                jval!({"query": r#"CREATE (a:Person {key:"x", age:40, note:"delete me"})"#}),
            )
            .unwrap(),
            None,
        )
        .expect("an additive write with a literal saying delete is not gated");
        cypher_logic(
            &db,
            from_value(jval!({"query": r#"MATCH (a:Person) WHERE key(a) = "x" SET a.age = 41"#}))
                .unwrap(),
            None,
        )
        .expect("SET is additive");

        for q in [
            r#"MATCH (a:Person) WHERE key(a) = "x" REMOVE a.age"#,
            r#"MATCH (a:Person) WHERE key(a) = "x" DETACH DELETE a"#,
            r#"match (a:Person) where key(a) = "x" delete a"#,
        ] {
            let err = cypher_logic(&db, from_value(jval!({"query": q})).unwrap(), None)
                .expect_err("a destructive statement without confirm must be refused")
                .to_string();
            assert!(err.contains("confirm: true"), "{q}: {err}");
        }
        let plane = db.plane("startup").unwrap();
        assert!(
            plane.node_by_key("x").unwrap().is_some(),
            "refused means untouched"
        );

        let out = cypher_logic(
            &db,
            from_value(jval!({
                "query": r#"MATCH (a:Person) WHERE key(a) = "x" DETACH DELETE a"#,
                "confirm": true
            }))
            .unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(out["nodes_deleted"], jval!(1));
        assert!(plane.node_by_key("x").unwrap().is_none());
    }

    #[test]
    fn a_keyword_is_told_from_a_literal_and_a_property() {
        assert!(destroys("MATCH (n) DELETE n"));
        assert!(destroys("MATCH (n) remove n:Label"));
        assert!(destroys("MATCH (n) WHERE n.x = 'a' REMOVE n.x"));
        assert!(!destroys(r#"CREATE (n {note: "please delete"})"#));
        assert!(!destroys("MATCH (n) WHERE n.remove = 1 RETURN n"));
        assert!(!destroys("MATCH (n) RETURN n.delete"));
        assert!(!destroys("MATCH (n:`delete`) RETURN n"));
        // A backslash inside a backtick name is a character of the name, as
        // the parser reads it — not an escape that hides the clause after it.
        assert!(destroys("MATCH (n:`a\\`) DETACH DELETE n"));
        assert!(destroys("MATCH (`n\\`) DETACH DELETE `n\\`"));
        assert!(destroys(r#"MATCH (n) WHERE n.x = 'a\'b' DELETE n"#));
        assert!(!destroys(
            "MATCH (n) WHERE n.x = 'it''s' SET n.deleted = true"
        ));
    }

    /// The stdio binary's retention reading: unset is the served default,
    /// `0` is unbounded, a count is itself, and a non-count is refused rather
    /// than silently becoming the default.
    #[test]
    fn the_stdio_retention_is_read_like_the_servers() {
        assert_eq!(
            retain_commits_try_from(None),
            Ok(Some(DEFAULT_RETAIN_COMMITS))
        );
        assert_eq!(retain_commits_try_from(Some("0")), Ok(None));
        assert_eq!(retain_commits_try_from(Some(" 7 ")), Ok(Some(7)));
        let err = retain_commits_try_from(Some("many")).unwrap_err();
        assert_eq!(
            err,
            McpError::RetainCommits {
                value: "many".to_string()
            }
        );
        assert!(err.to_string().contains(ENV_RETAIN_COMMITS));
    }

    /// Applying is confirmed before anything is read or any provider called.
    #[test]
    fn digest_apply_needs_confirm() {
        let db = Database::in_memory().unwrap();
        let req: Digest =
            from_value(jval!({"text": "Ada wrote the first program.", "apply": true})).unwrap();
        let err = digest_logic(&db, req, DigestTuning::default(), true, None)
            .expect_err("apply without confirm must be refused")
            .to_string();
        assert!(err.contains("confirm: true"), "{err}");
        // A dry-run over the same text is not gated: it stops later, at the
        // provider, which is the point — nothing destructive was asked.
        let req: Digest = from_value(jval!({"text": "Ada wrote the first program."})).unwrap();
        let err = digest_logic(&db, req, DigestTuning::default(), true, None)
            .expect_err("no provider in tests")
            .to_string();
        assert!(!err.contains("confirm"), "{err}");
    }

    /// Stamp the fixture's plane as a digest would: it now mirrors a commit.
    fn mirrored(db: &Database) {
        let plane = db.plane("startup").unwrap();
        let mut props = plane.properties().unwrap();
        props.insert(
            "synced_commit".into(),
            PropDesc::new(PropValue::Str("0123456789abcdef0123".into())),
        );
        plane.set_properties(props).unwrap();
    }

    /// The grammar rides on the failure, and only the part the statement
    /// reached for — so the listing can stay short and the retry informed.
    #[test]
    fn cypher_parse_error_carries_the_grammar_it_needed() {
        let db = fixture();
        let err = cypher_logic(
            &db,
            from_value(jval!({"query": "SEARCH (d:Doc) NEAR 'x' RETURN"})).unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.starts_with("syntax error"), "{err}");
        assert!(err.contains("grammar:"), "{err}");
        assert!(err.contains("SEARCH (v:Label) [ON prop] NEAR"), "{err}");
        assert!(
            !err.contains("HYBRID (v:Label)"),
            "not the whole language: {err}"
        );
    }

    /// A plane a digest keeps in step with a tree is not the agent's to
    /// rewrite by hand: the fold would undo it. `write_nodes` still works
    /// there, since a fold leaves nodes it does not own alone.
    #[test]
    fn cypher_refuses_writes_on_a_mirrored_plane() {
        let db = fixture();
        mirrored(&db);
        let err = cypher_logic(
            &db,
            from_value(jval!({"query": r#"CREATE (a:Person {key:"x"})"#})).unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("mirrors a source tree"), "{err}");
        assert!(err.contains("commit 0123456789ab"), "{err}");
        assert!(err.contains("write_nodes"), "{err}");
        assert!(
            db.plane("startup")
                .unwrap()
                .node_by_key("x")
                .unwrap()
                .is_none(),
            "the refused write must not have landed"
        );
        write_nodes_logic(
            &db,
            from_value(jval!({"nodes": [{"external_key": "note", "labels": ["Note"]}]})).unwrap(),
            None,
        )
        .unwrap();
    }

    /// `RETURN n` on a mirrored plane answers in the compact text the agent
    /// verbs speak; the same query on a plane the agent built keeps records.
    #[test]
    fn cypher_answers_a_mirrored_plane_in_compact_text() {
        let db = fixture();
        let query =
            || from_value(jval!({"query": "MATCH (n:Doc) RETURN n ORDER BY n.year"})).unwrap();
        let records = cypher_logic(&db, query(), None).unwrap();
        assert_eq!(records[0]["external_key"], jval!("d0"));

        mirrored(&db);
        let text = cypher_logic(&db, query(), None).unwrap();
        let text = text.as_str().expect("compact text on a mirrored plane");
        assert!(
            text.starts_with("2 nodes\nsynced: commit 0123456789ab\n"),
            "{text}"
        );
        assert!(text.contains("d0  Doc\n"), "{text}");
        assert!(text.contains("d1  Doc\n"), "{text}");

        // A projection is a table on either kind of plane.
        let table = cypher_logic(
            &db,
            from_value(jval!({"query": "MATCH (n:Doc) RETURN count(*) AS docs"})).unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(table["rows"], jval!([[2]]));
    }

    #[test]
    fn write_edges_reports_unknown_endpoint() {
        let db = fixture();
        let err = write_edges_logic(
            &db,
            from_value(jval!({"edges": [{"src_key": "d0", "dst_key": "ghost", "type": "X"}]}))
                .unwrap(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("ghost"));
    }

    #[test]
    fn create_and_drop_plane_logic() {
        let db = Database::in_memory().unwrap();
        create_plane_logic(&db, from_value(jval!({"name": "scratch"})).unwrap()).unwrap();
        assert!(db.plane("scratch").is_ok());
        drop_plane_logic(
            &db,
            from_value(jval!({"name": "scratch", "confirm": true})).unwrap(),
        )
        .unwrap();
        assert!(db.plane("scratch").is_err());
    }

    #[test]
    fn helpers_parse_metric_and_dir() {
        assert_eq!(parse_metric(Some("l2")), Metric::L2);
        assert_eq!(parse_metric(Some("DOT")), Metric::Dot);
        assert_eq!(parse_metric(None), Metric::Cosine);
        assert!(matches!(parse_dir(Some("in")), Dir::In));
        assert!(matches!(parse_dir(Some("both")), Dir::Both));
        assert!(matches!(parse_dir(None), Dir::Out));
    }
}

#[cfg(test)]
mod grep_tests {
    use super::*;

    fn req(pattern: &str) -> GrepReq {
        GrepReq {
            pattern: pattern.into(),
            ..Default::default()
        }
    }

    /// A small tree: two Rust functions, a Python file, a doc, a build
    /// directory and a binary.
    fn tree(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("drsg-grep-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(
            dir.join("src/a.rs"),
            "fn main() {\n    // needle here\n}\nfn other() {\n    let needle = 1;\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/b.py"), "needle = 1\n").unwrap();
        std::fs::write(dir.join("docs/c.md"), "needle prose\n").unwrap();
        std::fs::write(dir.join("target/b.rs"), "// needle in build output\n").unwrap();
        std::fs::write(dir.join("blob.bin"), b"nee\0dle").unwrap();
        dir
    }

    /// A symlink inside the tree that points outside it is a file the tree
    /// does not hold: `grep` must not follow it, however plausibly it is
    /// named — a checkout an agent works in is not a trusted place. One that
    /// stays inside is read like any other file.
    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_tree_is_not_followed() {
        let dir = tree("symlink");
        let outside = dir
            .parent()
            .unwrap()
            .join(format!("drsg-grep-outside-{}.txt", std::process::id()));
        std::fs::write(&outside, "needle secret outside\n").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("src/leak.rs")).unwrap();
        std::os::unix::fs::symlink(dir.join("docs/c.md"), dir.join("src/inside.md")).unwrap();

        let out = grep_tree(&dir, &req("needle"), None).unwrap();
        assert!(
            !out.contains("secret outside"),
            "followed a symlink out of the tree: {out}"
        );
        assert!(!out.contains("leak.rs"), "{out}");
        assert!(out.contains("src/inside.md:1: needle prose"), "{out}");

        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_lines_skips_build_dirs_and_binaries() {
        let dir = tree("basic");

        let out = grep_tree(&dir, &req("needle"), None).unwrap();
        assert!(out.contains("src/a.rs:2:"), "{out}");
        assert!(!out.contains("target/"), "build dirs are skipped: {out}");
        assert!(!out.contains("blob.bin"), "binaries are skipped: {out}");
        // Sorted, depth-first: which hits survive `max_results` depends on it,
        // so the order is part of the answer and not an accident of the walk.
        let order: Vec<&str> = out.lines().filter(|l| l.contains(':')).collect();
        assert!(
            order
                .iter()
                .position(|l| l.starts_with("docs/c.md"))
                .zip(order.iter().position(|l| l.starts_with("src/a.rs")))
                .is_some_and(|(docs, src)| docs < src),
            "{out}"
        );

        let none = grep_tree(&dir, &req("absent-text"), None).unwrap();
        assert!(none.contains("no matches"));

        let folded = grep_tree(
            &dir,
            &GrepReq {
                pattern: "NEEDLE".into(),
                ignore_case: Some(true),
                max_results: Some(1),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(folded.contains("docs/c.md:1:"), "{folded}");
        assert!(folded.contains("capped at 1"), "{folded}");

        assert!(
            grep_tree(&dir, &req("  "), None).is_err(),
            "empty pattern refused"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a project calls derived, this search calls derived: a generated
    /// file is not the source it was generated from, and a hit in it buries
    /// the hit that matters. `all_files` is how to see it anyway, and a zero
    /// result says the rules were applied rather than letting an ignored file
    /// read as a file that does not exist.
    #[test]
    fn ignored_files_are_skipped_unless_all_files_is_asked_for() {
        let dir = tree("ignored");
        std::fs::write(dir.join(".gitignore"), "generated/\n*.min.js\n").unwrap();
        std::fs::create_dir_all(dir.join("generated")).unwrap();
        std::fs::write(dir.join("generated/page.html"), "needle rendered\n").unwrap();
        std::fs::write(dir.join("bundle.min.js"), "needle bundled\n").unwrap();
        std::fs::write(dir.join("src/keep.rs"), "// needle kept\n").unwrap();

        let out = grep_tree(&dir, &req("needle"), None).unwrap();
        assert!(out.contains("src/keep.rs:1:"), "{out}");
        assert!(!out.contains("generated/page.html"), "{out}");
        assert!(!out.contains("bundle.min.js"), "{out}");
        // The ignore file itself is source: it is a dotfile, not a dot-dir.
        let dotfile = grep_tree(&dir, &req("generated/"), None).unwrap();
        assert!(dotfile.contains(".gitignore:1:"), "{dotfile}");

        let all = grep_tree(
            &dir,
            &GrepReq {
                pattern: "needle".into(),
                all_files: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(all.contains("generated/page.html:1:"), "{all}");
        assert!(all.contains("bundle.min.js:1:"), "{all}");
        // `all_files` reaches what the rules exclude, never what is not source
        // at all: a build directory and a binary stay out either way.
        assert!(!all.contains("target/"), "{all}");
        assert!(!all.contains("blob.bin"), "{all}");

        let none = grep_tree(&dir, &req("absent-text"), None).unwrap();
        assert!(none.contains("ignored files were not searched"), "{none}");
        let none_all = grep_tree(
            &dir,
            &GrepReq {
                pattern: "absent-text".into(),
                all_files: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(
            !none_all.contains("ignored files were not searched"),
            "{none_all}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn regex_path_scope_and_context_lines() {
        let dir = tree("regex");

        // A regex: two declarations, and nothing from the Python file.
        let fns = grep_tree(
            &dir,
            &GrepReq {
                pattern: r"^fn \w+\(".into(),
                regex: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(fns.contains("src/a.rs:1: fn main()"), "{fns}");
        assert!(fns.contains("src/a.rs:4: fn other()"), "{fns}");
        assert!(!fns.contains("b.py"), "{fns}");
        // The same text is not a regex unless asked.
        let literal = grep_tree(&dir, &req(r"^fn \w+\("), None).unwrap();
        assert!(literal.contains("no matches"), "{literal}");
        let bad = grep_tree(
            &dir,
            &GrepReq {
                pattern: "(".into(),
                regex: Some(true),
                ..Default::default()
            },
            None,
        );
        assert!(bad.is_err(), "an invalid regex is an error, not a literal");

        // Scope: by extension, by directory, by file.
        let py = grep_tree(
            &dir,
            &GrepReq {
                pattern: "needle".into(),
                path: Some(".py".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(py.contains("src/b.py:1:") && !py.contains("a.rs"), "{py}");
        let docs = grep_tree(
            &dir,
            &GrepReq {
                pattern: "needle".into(),
                path: Some("docs/".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(
            docs.contains("docs/c.md:1:") && !docs.contains("src/"),
            "{docs}"
        );
        let file = grep_tree(
            &dir,
            &GrepReq {
                pattern: "needle".into(),
                path: Some("src/a.rs".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(
            file.contains("src/a.rs:2:") && !file.contains("b.py"),
            "{file}"
        );
        let elsewhere = grep_tree(
            &dir,
            &GrepReq {
                pattern: "needle".into(),
                path: Some("nowhere".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(elsewhere.contains("searched only `nowhere`"), "{elsewhere}");

        // Context: the neighbours carry `-`, the hit `:`, and two hits close
        // together share their overlap rather than printing it twice.
        let around = grep_tree(
            &dir,
            &GrepReq {
                pattern: "needle".into(),
                path: Some("src/a.rs".into()),
                context: Some(1),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let expected = "src/a.rs:1- fn main() {\n\
                        src/a.rs:2:     // needle here\n\
                        src/a.rs:3- }\n\
                        src/a.rs:4- fn other() {\n\
                        src/a.rs:5:     let needle = 1;\n\
                        src/a.rs:6- }\n";
        assert_eq!(around, expected);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hits_name_the_symbol_they_fall_in() {
        let dir = tree("symbols");
        let symbols = SymbolIndex {
            by_file: [(
                "src/a.rs".to_string(),
                vec![(1, "a::main".to_string()), (4, "a::other".to_string())],
            )]
            .into_iter()
            .collect(),
        };
        let out = grep_tree(
            &dir,
            &GrepReq {
                pattern: "needle".into(),
                path: Some("src/a.rs".into()),
                ..Default::default()
            },
            Some(&symbols),
        )
        .unwrap();
        assert_eq!(
            out,
            "src/a.rs:2:     // needle here\n    in a::main\n\
             src/a.rs:5:     let needle = 1;\n    in a::other\n\
             context <key> expands any symbol named above; snippet <key> shows its source\n"
        );
        // A line above every declaration belongs to nothing.
        assert_eq!(symbols.enclosing("src/a.rs", 0), None);
        assert_eq!(symbols.enclosing("src/a.rs", 3), Some("a::main"));
        assert_eq!(symbols.enclosing("src/none.rs", 3), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_index_reads_file_and_line_off_the_plane() {
        let db = Database::in_memory().unwrap();
        db.create_plane("p", dr_strange_core::Properties::new())
            .unwrap();
        write_nodes_logic(
            &db,
            serde_json::from_value(jval!({"plane": "p", "nodes": [
                {"external_key": "m::f", "labels": ["Function"],
                 "properties": {"file": "src/m.rs", "line": 10}},
                {"external_key": "m::g", "labels": ["Function"],
                 "properties": {"file": "src/m.rs", "line": 30}},
                {"external_key": "loose", "labels": ["Note"], "properties": {}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
        let plane = db.plane("p").unwrap();
        let index = SymbolIndex::from_plane(&plane).unwrap();
        assert_eq!(index.enclosing("src/m.rs", 12), Some("m::f"));
        assert_eq!(index.enclosing("src/m.rs", 30), Some("m::g"));
        assert_eq!(index.enclosing("src/m.rs", 9), None);
    }

    /// A regex handed to a literal search returns `no matches` — the same words
    /// a real absence returns. Both observed cases came back silent and were
    /// written up as "checked, not present"; the note is what breaks the tie.
    #[test]
    fn a_regex_shaped_pattern_says_why_it_found_nothing() {
        let dir = std::env::temp_dir().join(format!("drsg-grep-re-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();

        for pattern in ["alpha|beta", r#"TrimPrefix(.*"models/""#] {
            let out = grep_tree(&dir, &req(pattern), None).unwrap();
            assert!(out.contains("no matches"), "{pattern}: {out}");
            assert!(out.contains("regexp pattern"), "{pattern}: {out}");
            assert!(
                out.contains("retry this search with `regex` flag set to true"),
                "{pattern}: {out}"
            );
        }
        // Each half on its own is found, which is the whole point of the note.
        assert!(
            grep_tree(&dir, &req("alpha"), None)
                .unwrap()
                .contains("a.rs:1:")
        );

        // Having asked for a regex, an empty result means what it says — the
        // note would be telling the caller about a choice they already made.
        let asked = grep_tree(
            &dir,
            &GrepReq {
                pattern: "gamma|delta".into(),
                regex: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(asked.contains("no matches"), "{asked}");
        assert!(!asked.contains("regexp pattern"), "{asked}");

        // A genuine absence stays quiet — the note must not fire on every miss,
        // or it stops being read.
        let plain = grep_tree(&dir, &req("gamma"), None).unwrap();
        assert!(plain.contains("no matches"), "{plain}");
        assert!(!plain.contains("regexp pattern"), "{plain}");
        // Nor on a literal that merely contains a paren or a dot.
        let paren = grep_tree(&dir, &req("gamma(x)"), None).unwrap();
        assert!(!paren.contains("regexp pattern"), "{paren}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod snippet_tests {
    use dr_strange_core::{PropDesc, PropValue, Properties};
    use serde_json::from_value;

    use super::*;

    /// Two trees, same relative path, different content — the shape that makes
    /// reading the wrong one silent rather than an error.
    fn two_repos(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let base = std::env::temp_dir().join(format!("drsg-snippet-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("repo-a"), base.join("repo-b"));
        for (dir, body) in [
            (&a, "fn f() { \"from repo A\" }"),
            (&b, "fn f() { \"from repo B\" }"),
        ] {
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), format!("{body}\n")).unwrap();
        }
        (a, b)
    }

    /// A symbol that records where it ends, in a file long enough that the
    /// old fixed guess would have run past it.
    fn plane_with_extent(db: &Database, name: &str, root: &std::path::Path, end: i64) {
        db.create_plane(name, Properties::new()).unwrap();
        write_nodes_logic(
            db,
            from_value(jval!({"plane": name, "nodes": [
                {"external_key": "f", "labels": ["Function"],
                 "properties": {"file": "src/lib.rs", "line": 2, "end_line": end}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
        let plane = db.plane(name).unwrap();
        let mut props = plane.properties().unwrap();
        props.insert(
            "synced_root".into(),
            PropDesc::described(
                "directory the facts were parsed from",
                PropValue::Str(root.display().to_string()),
            ),
        );
        plane.set_properties(props).unwrap();
    }

    /// A parser knows where a declaration stops, and until it recorded that
    /// this read a fixed forty lines after the first — most of it whatever
    /// happened to follow. The extent is now the default.
    #[test]
    fn a_symbol_is_read_to_its_recorded_end_not_a_fixed_guess() {
        let dir = std::env::temp_dir().join(format!("drsg-extent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let body: String = (1..=60).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.join("src/lib.rs"), body).unwrap();

        let db = Database::in_memory().unwrap();
        plane_with_extent(&db, "p", &dir, 4);
        let out = ask(&db, &dir, "p", "f", None).unwrap();
        assert!(out.starts_with("src/lib.rs:2 (3 lines)"), "{out}");
        assert!(out.contains("line 4"), "{out}");
        assert!(!out.contains("line 5"), "read past the symbol: {out}");
        // The file continues; this symbol does not. "Reads on" here would
        // send a reader into the next declaration thinking it was still in
        // this one.
        assert!(!out.contains("continues"), "{out}");

        // Cut short by an explicit `lines`, it does say so.
        let cut = ask(&db, &dir, "p", "f", Some(2)).unwrap();
        assert!(cut.contains("continues"), "{cut}");

        // An explicit `lines` still wins over the extent.
        let more = ask(&db, &dir, "p", "f", Some(10)).unwrap();
        assert!(more.contains("line 11"), "{more}");

        // A node whose parser records no extent keeps the old behaviour.
        let plain = Database::in_memory().unwrap();
        plane_with(&plain, "p", Some(&dir));
        let out = ask(&plain, &dir, "p", "f", None).unwrap();
        assert!(out.starts_with("src/lib.rs:1 (40 lines)"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plane whose facts were parsed from `root`, holding one symbol at
    /// `src/lib.rs:1`. `root = None` leaves the plane without a sync point,
    /// as a hand-built plane has.
    fn plane_with(db: &Database, name: &str, root: Option<&std::path::Path>) {
        db.create_plane(name, Properties::new()).unwrap();
        write_nodes_logic(
            db,
            from_value(jval!({"plane": name, "nodes": [
                {"external_key": "f", "labels": ["Function"],
                 "properties": {"file": "src/lib.rs", "line": 1}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
        if let Some(root) = root {
            let plane = db.plane(name).unwrap();
            let mut props = plane.properties().unwrap();
            props.insert(
                "synced_root".into(),
                PropDesc::described(
                    "directory the facts were parsed from",
                    PropValue::Str(root.display().to_string()),
                ),
            );
            plane.set_properties(props).unwrap();
        }
    }

    fn snippet(db: &Database, fallback: Option<&std::path::Path>, plane: &str) -> String {
        snippet_logic(
            db,
            fallback,
            from_value(jval!({"plane": plane, "name": "f"})).unwrap(),
        )
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
    }

    /// Every way a `snippet` argument or a node property can name a file the
    /// tree does not hold: `..`, an absolute path, a symlink planted in the
    /// tree. Each is refused with an error, never read.
    #[cfg(unix)]
    #[test]
    fn a_file_outside_the_tree_is_never_read() {
        let (a, _b) = two_repos("contain");
        let outside = a.parent().unwrap().join("secret.txt");
        std::fs::write(&outside, "top secret\n").unwrap();
        std::os::unix::fs::symlink(&outside, a.join("src/link.rs")).unwrap();
        let db = Database::in_memory().unwrap();
        plane_with(&db, "p", Some(&a));

        for name in [
            "../secret.txt:1",
            &format!("{}:1", outside.display()),
            "src/link.rs:1",
            "src/../../secret.txt:1-2",
        ] {
            let err = ask(&db, &a, "p", name, None).unwrap_err().to_string();
            assert!(
                err.contains("refusing to read") || err.contains("outside"),
                "{name}: {err}"
            );
        }
        // The range form still reads what is inside.
        assert!(
            ask(&db, &a, "p", "src/lib.rs:1", None)
                .unwrap()
                .contains("from repo A")
        );

        // A node whose `file` property points outside: the property is data
        // the parser wrote — or an agent did with write_nodes — not a path the
        // operator chose.
        for (key, file) in [
            ("abs", outside.display().to_string()),
            ("dots", "../secret.txt".to_string()),
            ("link", "src/link.rs".to_string()),
        ] {
            write_nodes_logic(
                &db,
                from_value(jval!({"plane": "p", "nodes": [
                    {"external_key": key, "labels": ["Function"],
                     "properties": {"file": file, "line": 1}}
                ]}))
                .unwrap(),
                None,
            )
            .unwrap();
            let err = ask(&db, &a, "p", key, None).unwrap_err().to_string();
            assert!(!err.contains("top secret"), "{key}: {err}");
            assert!(
                err.contains("refusing to read") || err.contains("outside"),
                "{key}: {err}"
            );
        }
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// On a shared server a plane's `synced_root` is data, not the operator's
    /// choice: without local files it is read only inside the attached tree.
    /// With no tree attached at all, nothing is read.
    #[test]
    fn a_shared_server_reads_only_inside_the_attached_tree() {
        let (a, b) = two_repos("shared");
        let db = Database::in_memory().unwrap();
        plane_with(&db, "repo-b", Some(&b));
        let req = || from_value(jval!({"plane": "repo-b", "name": "f"})).unwrap();
        let text = |v: AnyResult<Value>| v.map(|v| v.as_str().unwrap().to_string());

        // Attached to repo-a, plane root is repo-b: not inside, refused.
        let shared = TreeAccess {
            attached: Some(&a),
            granted: None,
            plane_roots: false,
        };
        let err = text(snippet_logic_in(&db, shared, req()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("not inside any directory this server reads"),
            "{err}"
        );
        assert!(err.contains("mount_root"), "it names every way in: {err}");

        // A mount's grant is a second readable directory, not a widening:
        // a plane inside it is read, one outside both is still refused.
        let granted = TreeAccess {
            attached: None,
            granted: Some(&b),
            plane_roots: false,
        };
        assert!(text(snippet_logic_in(&db, granted, req())).is_ok());
        let elsewhere = tempfile::tempdir().unwrap();
        let other = TreeAccess {
            attached: None,
            granted: Some(elsewhere.path()),
            plane_roots: false,
        };
        assert!(text(snippet_logic_in(&db, other, req())).is_err());

        // Nothing attached, no local files: nothing is read.
        let none = TreeAccess::default();
        let err = text(snippet_logic_in(&db, none, req()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no source tree attached"), "{err}");

        // Attached to the parent of both: repo-b is inside, so it is read.
        let parent = a.parent().unwrap();
        let wide = TreeAccess {
            attached: Some(parent),
            granted: None,
            plane_roots: false,
        };
        assert!(
            text(snippet_logic_in(&db, wide, req()))
                .unwrap()
                .contains("from repo B")
        );

        // The local policy (stdio, CLI) reads the plane's own root as before.
        assert!(
            text(snippet_logic(&db, Some(&a), req()))
                .unwrap()
                .contains("from repo B")
        );
        let _ = std::fs::remove_dir_all(parent);
    }

    /// The bug this guards: `snippet` resolved the *node* in the requested
    /// plane but read the *file* from whichever tree the process was started
    /// with. With a second code plane on the same server that returns another
    /// repository's file at the same relative path — plausible text, no error.
    /// So the assertion is on content, not on success.
    #[test]
    fn reads_the_planes_own_root_not_the_servers() {
        let (a, b) = two_repos("own-root");
        let db = Database::in_memory().unwrap();
        plane_with(&db, "repo-b", Some(&b));

        // The process is watching repo-a — the wrong tree for this plane.
        let out = snippet(&db, Some(&a), "repo-b");
        assert!(
            out.contains("from repo B"),
            "read the wrong repository's file: {out}"
        );
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// A plane with no recorded root still works off the attached tree: that is
    /// the plain `serve` + `[server] source_root` case, and every plane digested
    /// before `synced_root` existed.
    #[test]
    fn falls_back_to_the_attached_tree() {
        let (a, _b) = two_repos("fallback");
        let db = Database::in_memory().unwrap();
        plane_with(&db, "hand-built", None);

        let out = snippet(&db, Some(&a), "hand-built");
        assert!(out.contains("from repo A"), "{out}");

        // No plane root and no attached tree is an error, not a wrong answer.
        let db2 = Database::in_memory().unwrap();
        plane_with(&db2, "hand-built", None);
        assert!(
            snippet_logic(
                &db2,
                None,
                from_value(jval!({"plane": "hand-built", "name": "f"})).unwrap()
            )
            .is_err()
        );
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    fn ask(
        db: &Database,
        root: &std::path::Path,
        plane: &str,
        name: &str,
        lines: Option<usize>,
    ) -> AnyResult<String> {
        snippet_logic(
            db,
            Some(root),
            from_value(jval!({"plane": plane, "name": name, "lines": lines})).unwrap(),
        )
        .map(|v| v.as_str().unwrap().to_string())
    }

    /// A symbol answer ends by naming the call that expands it, and one that
    /// stops short of the body's end says how to read on.
    #[test]
    fn a_symbol_answer_points_at_context_and_at_the_rest() {
        let (a, _b) = two_repos("hint");
        std::fs::write(
            a.join("src/lib.rs"),
            (1..=12).map(|i| format!("line {i}\n")).collect::<String>(),
        )
        .unwrap();
        let db = Database::in_memory().unwrap();
        plane_with(&db, "p", Some(&a));

        let out = ask(&db, &a, "p", "f", Some(5)).unwrap();
        assert!(out.starts_with("src/lib.rs:1 (5 lines)\n"), "{out}");
        assert!(out.contains("    5 | line 5\n"), "{out}");
        assert!(
            out.contains("snippet src/lib.rs:6-10 reads on"),
            "the rest is one call away: {out}"
        );
        assert!(
            out.ends_with("context f — callers, callees and every other edge\n"),
            "{out}"
        );

        // Asking for more than there is: no continuation line.
        let whole = ask(&db, &a, "p", "f", Some(50)).unwrap();
        assert!(!whole.contains("reads on"), "{whole}");
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// `path:line` and `path:start-end` read a file directly, anchored to the
    /// symbol the range opens in.
    #[test]
    fn a_range_reads_the_file_and_names_the_symbol_it_opens_in() {
        let (a, _b) = two_repos("range");
        std::fs::write(
            a.join("src/lib.rs"),
            (1..=20).map(|i| format!("line {i}\n")).collect::<String>(),
        )
        .unwrap();
        let db = Database::in_memory().unwrap();
        plane_with(&db, "p", Some(&a));

        let out = ask(&db, &a, "p", "src/lib.rs:3-5", None).unwrap();
        assert_eq!(
            out,
            "src/lib.rs:3-5 (3 lines of 20)\nin f\n    3 | line 3\n    4 | line 4\n    5 | line 5\n\
             … src/lib.rs continues to line 20; snippet src/lib.rs:6-20 reads on\n"
        );
        let one = ask(&db, &a, "p", "src/lib.rs:20", None).unwrap();
        assert!(
            one.starts_with("src/lib.rs:20-20 (1 lines of 20)\n"),
            "{one}"
        );
        assert!(!one.contains("reads on"), "{one}");
        let past = ask(&db, &a, "p", "src/lib.rs:21", None);
        assert!(past.is_err(), "a line past the end is an error");
        // A range through a file the plane knows nothing about still reads.
        std::fs::write(a.join("notes.md"), "a\nb\n").unwrap();
        let notes = ask(&db, &a, "p", "notes.md:1-2", None).unwrap();
        assert!(
            notes.starts_with("notes.md:1-2 (2 lines of 2)\n    1 | a\n"),
            "{notes}"
        );
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    #[test]
    fn a_miss_points_at_grep_and_ambiguity_lists_the_candidates() {
        let (a, _b) = two_repos("miss");
        let db = Database::in_memory().unwrap();
        plane_with(&db, "p", Some(&a));
        write_nodes_logic(
            &db,
            from_value(jval!({"plane": "p", "nodes": [
                {"external_key": "x::f", "labels": ["Function"],
                 "properties": {"file": "src/lib.rs", "line": 1}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();

        let miss = ask(&db, &a, "p", "nothing_here", None)
            .unwrap_err()
            .to_string();
        assert!(miss.contains("`grep` finds the text"), "{miss}");
        assert!(miss.contains("snippet <path>:<line>"), "{miss}");

        // `f` is exact for the key `f`; `::f` as a suffix is not ambiguous
        // either — but a substring that hits both is, and both are named.
        let both = ask(&db, &a, "p", "f", None);
        assert!(both.is_ok(), "an exact key wins outright");
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    #[test]
    fn a_range_is_told_from_a_symbol_by_its_shape() {
        assert_eq!(parse_range("src/lib.rs:12"), Some(("src/lib.rs", 12, 12)));
        assert_eq!(parse_range("src/lib.rs:3-5"), Some(("src/lib.rs", 3, 5)));
        assert_eq!(parse_range("README.md:1"), Some(("README.md", 1, 1)));
        assert_eq!(parse_range("a::b"), None);
        assert_eq!(parse_range("a::b:3"), None);
        assert_eq!(
            parse_range("plain:3"),
            None,
            "no separator, no extension: a name"
        );
        assert_eq!(parse_range("src/lib.rs:0"), None, "lines start at 1");
        assert_eq!(parse_range("src/lib.rs:5-3"), None, "backwards");
    }
}

#[cfg(test)]
mod runs_tests {
    use dr_strange_replay::{claude_code, fold};
    use serde_json::from_value;

    use super::*;

    fn imported() -> Database {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../dr-strange-replay/tests/fixtures/claude-code");
        let export = claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap();
        let db = Database::in_memory().unwrap();
        let plane = fold::RunsPlane::of("repo");
        fold::fold(
            &db,
            &plane,
            &fold::Import::plain(fold::Source::CLAUDE_CODE, &export),
            fold::Mode::Apply,
        )
        .unwrap();
        db
    }

    fn answer(db: &Database, req: Value) -> AnyResult<String> {
        match runs_logic(db, from_value(req).unwrap())? {
            Value::String(out) => Ok(out),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_code_plane_and_the_runs_plane_name_the_same_listing() {
        let db = imported();
        let by_code = answer(&db, jval!({"plane": "repo"})).unwrap();
        assert!(
            by_code.starts_with("`repo_runs`: 3 run(s) of 1 task(s)"),
            "{by_code}"
        );
        assert_eq!(answer(&db, jval!({"plane": "repo_runs"})).unwrap(), by_code);
    }

    #[test]
    fn a_task_filter_reaches_the_listing() {
        let out = answer(
            &imported(),
            jval!({"plane": "repo", "task": "nothing like it"}),
        )
        .unwrap();
        assert!(
            out.contains("tasks matching `nothing like it`: 0 run(s) of 0 task(s)"),
            "{out}"
        );
    }

    #[test]
    fn a_summary_selector_limit_and_withheld_text_reach_the_listing() {
        let db = imported();
        let summed = answer(&db, jval!({"plane": "repo", "summary": true, "limit": 1})).unwrap();
        assert!(summed.contains("declared name(s), 3 run(s)"), "{summed}");
        assert!(summed.contains("raise the limit"), "{summed}");
        let none = answer(&db, jval!({"plane": "repo", "select": "served=replay"})).unwrap();
        assert!(none.contains(": 0 run(s) of 0 task(s)"), "{none}");
        assert!(answer(&db, jval!({"plane": "repo", "select": "fast"})).is_err());
        let bare = answer(&db, jval!({"plane": "repo", "no_text": true})).unwrap();
        assert!(!bare.contains("data"), "{bare}");
    }

    #[test]
    fn diff_and_show_answer_through_their_tools() {
        let db = imported();
        let text = |v: Value| match v {
            Value::String(out) => out,
            other => panic!("{other:?}"),
        };
        let req = jval!({"plane": "repo", "a": "nope", "b": "nope"});
        let out = text(diff_logic(&db, from_value(req).unwrap()).unwrap());
        assert!(
            out.contains("no declared name is or begins `nope`"),
            "{out}"
        );
        let run = db
            .plane("repo_runs")
            .unwrap()
            .query()
            .scan_label("Run")
            .nodes()
            .unwrap()[0]
            .external_key
            .clone()
            .unwrap();
        let req = jval!({"plane": "repo", "run": run, "step": 1});
        let out = text(show_logic(&db, from_value(req).unwrap()).unwrap());
        assert!(out.contains("message 1 · user"), "{out}");
        let full = jval!({"plane": "repo", "task": "data", "full": true});
        let whole = text(diverge_logic(&db, from_value(full).unwrap()).unwrap());
        let bare = jval!({"plane": "repo", "task": "data", "no_text": true});
        let withheld = text(diverge_logic(&db, from_value(bare).unwrap()).unwrap());
        assert!(whole.len() > withheld.len(), "{whole}\n{withheld}");
    }

    #[test]
    fn a_plane_with_no_runs_says_how_to_import_them() {
        let db = Database::in_memory().unwrap();
        let err = answer(&db, jval!({"plane": "repo"}))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("repo_runs") && err.contains("replay import"),
            "{err}"
        );
    }

    #[test]
    fn diverge_walks_the_task_it_is_named() {
        let req = jval!({"plane": "repo", "task": "data"});
        let out = match diverge_logic(&imported(), from_value(req).unwrap()).unwrap() {
            Value::String(out) => out,
            other => panic!("{other:?}"),
        };
        assert!(out.starts_with("`repo_runs` · task:"), "{out}");
        assert!(out.contains("2 branches at the environment"), "{out}");
    }

    #[test]
    fn compare_reports_both_sides_and_refuses_a_bad_selector() {
        let req = jval!({"plane": "repo", "a": "", "vs": "source=claude-code", "task": "data"});
        let out = match compare_logic(&imported(), from_value(req).unwrap()).unwrap() {
            Value::String(out) => out,
            other => panic!("{other:?}"),
        };
        assert!(out.starts_with("`repo_runs` · compare · task:"), "{out}");
        assert!(out.contains("B: source=claude-code · 3 run(s)"), "{out}");
        let bad = from_value(jval!({"plane": "repo", "a": "fast"})).unwrap();
        let err = compare_logic(&imported(), bad).unwrap_err().to_string();
        assert!(err.contains("`fast`"), "{err}");
    }

    #[test]
    fn forget_reports_first_and_removes_only_with_apply() {
        let db = imported();
        let run = db
            .plane("repo_runs")
            .unwrap()
            .query()
            .scan_label("Run")
            .nodes()
            .unwrap()[0]
            .external_key
            .clone()
            .unwrap();
        let text = |v: Value| match v {
            Value::String(out) => out,
            other => panic!("{other:?}"),
        };
        let dry = text(
            forget_logic(
                &db,
                from_value(jval!({"plane": "repo", "runs": [run]})).unwrap(),
            )
            .unwrap(),
        );
        assert!(dry.starts_with("would forget 1 run(s)"), "{dry}");
        let done = text(
            forget_logic(
                &db,
                from_value(jval!({"plane": "repo", "runs": [run], "apply": true})).unwrap(),
            )
            .unwrap(),
        );
        assert!(done.starts_with("forgot 1 run(s)"), "{done}");
        let again = text(
            forget_logic(
                &db,
                from_value(jval!({"plane": "repo", "runs": [run], "apply": true})).unwrap(),
            )
            .unwrap(),
        );
        assert!(again.contains("no run named"), "{again}");
    }

    #[test]
    fn stamp_resolves_the_commit_and_writes_only_with_apply() {
        let db = imported();
        let run = db
            .plane("repo_runs")
            .unwrap()
            .query()
            .scan_label("Run")
            .nodes()
            .unwrap()[0]
            .external_key
            .clone()
            .unwrap();
        let text = |v: Value| match v {
            Value::String(out) => out,
            other => panic!("{other:?}"),
        };
        let req = |apply: bool| {
            from_value::<StampReq>(
                jval!({"plane": "repo", "runs": [run], "rev": "beef", "apply": apply}),
            )
            .unwrap()
        };
        let dry = text(stamp_logic(&db, req(false)).unwrap());
        assert!(dry.starts_with("would stamp 1 run(s)"), "{dry}");
        let done = text(stamp_logic(&db, req(true)).unwrap());
        assert!(done.starts_with("stamped 1 run(s)"), "{done}");
        let err = stamp_logic(
            &db,
            from_value(jval!({"plane": "repo", "runs": [run], "rev": "main"})).unwrap(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("repo_git"), "{err}");
        let params =
            from_value(jval!({"plane": "repo", "runs": [run], "params": ["n=1"]})).unwrap();
        let params = text(stamp_logic(&db, params).unwrap());
        assert!(params.starts_with("would stamp `n=1`"), "{params}");
        let neither = from_value(jval!({"plane": "repo", "runs": [run]})).unwrap();
        assert!(
            stamp_logic(&db, neither)
                .unwrap_err()
                .to_string()
                .contains("or both")
        );
    }

    #[test]
    fn diverge_needs_a_task() {
        assert!(from_value::<DivergeReq>(jval!({"plane": "repo"})).is_err());
    }
}

#[cfg(test)]
mod deployed_tests {
    use dr_strange_core::Properties;
    use serde_json::from_value;

    use super::*;

    const SHA: &str = "9f2c1b7d8e5a1122334455667788990011223344";

    /// An ops plane holding one revision-tagged image.
    fn ops_plane(db: &Database, name: &str, reference: &str) {
        db.create_plane(name, Properties::new()).unwrap();
        write_nodes_logic(
            db,
            from_value(jval!({"plane": name, "nodes": [
                {"external_key": reference, "labels": ["Image"],
                 "properties": {"reference": reference, "tag": "sha-9f2c1b7", "revision": "9f2c1b7"}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
    }

    /// A history plane holding the commit that revision abbreviates.
    fn history_plane(db: &Database, name: &str) {
        db.create_plane(name, Properties::new()).unwrap();
        write_nodes_logic(
            db,
            from_value(jval!({"plane": name, "nodes": [
                {"external_key": format!("commit:{SHA}"), "labels": ["Commit"],
                 "properties": {"sha": SHA, "summary": "widen the retry window",
                                "author_name": "Ada", "committed_at": "2026-10-12T10:00:00+00:00",
                                "committed_ts": 3000}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
    }

    fn answer(db: &Database, req: Value) -> String {
        match deployed_logic(db, from_value(req).unwrap()).unwrap() {
            Value::String(out) => out,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn naming_the_code_plane_finds_the_ops_and_history_planes_beside_it() {
        let db = Database::in_memory().unwrap();
        db.create_plane("myrepo", Properties::new()).unwrap();
        ops_plane(&db, "myrepo_ops", "ghcr.io/acme/api:sha-9f2c1b7");
        history_plane(&db, "myrepo_git");

        let out = answer(&db, jval!({"plane": "myrepo"}));
        assert!(out.contains("→ 9f2c1b7d8e5a"), "{out}");
        assert!(
            out.contains("read the ops plane `myrepo_ops` against the history plane `myrepo_git`"),
            "{out}"
        );
    }

    /// A reader who names the ops plane itself means the same repository.
    #[test]
    fn naming_the_ops_plane_resolves_the_same_pair() {
        let db = Database::in_memory().unwrap();
        ops_plane(&db, "myrepo_ops", "ghcr.io/acme/api:sha-9f2c1b7");
        history_plane(&db, "myrepo_git");

        let out = answer(&db, jval!({"plane": "myrepo_ops"}));
        assert!(
            out.contains("read the ops plane `myrepo_ops` against the history plane `myrepo_git`"),
            "{out}"
        );
    }

    /// `drsg digest ./k8s` names its plane after the directory, so a tree's
    /// images are in the plane asked for and nowhere else. Until a digest
    /// routes them to a sibling, that plane *is* the ops plane.
    #[test]
    fn a_plane_with_no_ops_sibling_is_read_as_the_ops_plane_itself() {
        let db = Database::in_memory().unwrap();
        ops_plane(&db, "k8srepo", "ghcr.io/acme/api:sha-9f2c1b7");

        let out = answer(&db, jval!({"plane": "k8srepo"}));
        assert!(out.starts_with("1 image(s)"), "{out}");
        assert!(out.contains("read the ops plane `k8srepo` alone"), "{out}");
    }

    #[test]
    fn an_explicit_pairing_overrides_the_convention() {
        let db = Database::in_memory().unwrap();
        db.create_plane("myrepo", Properties::new()).unwrap();
        ops_plane(&db, "myrepo_ops", "ghcr.io/acme/api:sha-9f2c1b7");
        ops_plane(&db, "staging_ops", "ghcr.io/acme/api:sha-9f2c1b7");
        history_plane(&db, "elsewhere_git");

        let out = answer(
            &db,
            jval!({"plane": "myrepo", "ops": "staging_ops", "history": "elsewhere_git"}),
        );
        assert!(
            out.contains(
                "read the ops plane `staging_ops` against the history plane `elsewhere_git`"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_plane_that_does_not_exist_is_an_error_rather_than_an_empty_answer() {
        let db = Database::in_memory().unwrap();
        let err = deployed_logic(&db, from_value(jval!({"plane": "nope"})).unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("nope"), "{err}");
    }
}

/// `history`: the overview, and the join to a symbol's own commits.
#[cfg(test)]
mod history_tests {
    use super::*;
    use dr_strange_core::types::Properties;
    use serde_json::{from_value, json as jval};

    /// A code plane with one symbol and the history beside it, where one of
    /// two commits changed that symbol's file.
    fn repo() -> Database {
        let db = Database::in_memory().unwrap();
        db.create_plane("myrepo", Properties::new()).unwrap();
        db.create_plane("myrepo_git", Properties::new()).unwrap();
        write_nodes_logic(
            &db,
            from_value(jval!({"plane": "myrepo", "nodes": [
                {"external_key": "myrepo::alpha", "labels": ["Function"],
                 "properties": {"file": "src/a.rs", "line": 10}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
        write_nodes_logic(
            &db,
            from_value(jval!({"plane": "myrepo_git", "nodes": [
                {"external_key": "commit:aaa", "labels": ["Commit"],
                 "properties": {"short": "aaa", "summary": "touch a", "author_name": "Ada",
                                "committed_at": "2026-10-12T10:00:00+00:00", "committed_ts": 3000,
                                "files": ["src/a.rs"], "files_count": 1}},
                {"external_key": "commit:bbb", "labels": ["Commit"],
                 "properties": {"short": "bbb", "summary": "touch b", "author_name": "Ada",
                                "committed_at": "2026-10-11T10:00:00+00:00", "committed_ts": 2000,
                                "files": ["src/b.rs"], "files_count": 1}}
            ]}))
            .unwrap(),
            None,
        )
        .unwrap();
        db
    }

    /// No tree and no handlers: these cases ask for the listing, which must
    /// answer without either. `exact` has its own test over a real checkout.
    fn answer(db: &Database, req: Value) -> String {
        let parsers = dr_strange_llm::Plugins::from_handlers(Vec::new());
        match history_logic(
            db,
            TreeAccess::default(),
            &parsers,
            from_value(req).unwrap(),
        )
        .unwrap()
        {
            Value::String(out) => out,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn naming_the_code_plane_finds_the_history_beside_it_for_either_question() {
        let db = repo();
        let glance = answer(&db, jval!({"plane": "myrepo"}));
        assert!(glance.starts_with("2 commit(s)"), "{glance}");

        let joined = answer(&db, jval!({"plane": "myrepo", "name": "myrepo::alpha"}));
        assert!(
            joined.contains("src/a.rs — the file declaring `myrepo::alpha`"),
            "{joined}"
        );
        assert!(joined.contains("1 of 2 commit(s) changed it"), "{joined}");
        assert!(
            joined.contains("read the history plane `myrepo_git` against the code plane `myrepo`"),
            "{joined}"
        );
    }

    /// Naming the history plane answers the same, which is what makes the
    /// argument forgiving in both directions rather than one.
    #[test]
    fn naming_the_history_plane_resolves_the_same_pair() {
        let db = repo();
        let out = answer(&db, jval!({"plane": "myrepo_git", "name": "myrepo::alpha"}));
        assert!(out.contains("1 of 2 commit(s) changed it"), "{out}");
        assert!(
            out.contains("read the history plane `myrepo_git` against the code plane `myrepo`"),
            "{out}"
        );
    }

    #[test]
    fn a_plane_that_does_not_exist_is_an_error_rather_than_an_empty_answer() {
        let db = Database::in_memory().unwrap();
        let parsers = dr_strange_llm::Plugins::from_handlers(Vec::new());
        let err = history_logic(
            &db,
            TreeAccess::default(),
            &parsers,
            from_value(jval!({"plane": "nope"})).unwrap(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("nope"), "{err}");
    }

    /// A path is in scope for `exact` — one parse of the file names every
    /// declaration that moved — so it is not turned away for being a path.
    /// What stops it here is the missing checkout, and that is what it says.
    #[test]
    fn exact_on_a_path_is_not_refused_for_being_a_path() {
        let db = repo();
        let out = answer(
            &db,
            jval!({"plane": "myrepo", "name": "src/a.rs", "exact": true}),
        );
        assert!(out.contains("`exact` needs the git checkout"), "{out}");
        assert!(!out.contains("is a path"), "{out}");
    }

    /// With no checkout the listing still answers and says the pass could
    /// not run — the failure to avoid is a file-level answer that looks like
    /// a declaration-level one.
    #[test]
    fn exact_without_a_checkout_says_so_and_still_lists() {
        let db = repo();
        let out = answer(
            &db,
            jval!({"plane": "myrepo", "name": "myrepo::alpha", "exact": true}),
        );
        assert!(out.contains("1 of 2 commit(s) changed it"), "{out}");
        assert!(out.contains("`exact` needs the git checkout"), "{out}");
        // And the file-level caveat is still owed, since nothing settled it.
        assert!(
            out.contains("a commit is listed for changing the *file*"),
            "{out}"
        );
    }
}
