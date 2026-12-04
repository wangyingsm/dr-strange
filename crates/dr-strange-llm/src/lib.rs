//! dr-strange-llm — everything that talks to a language or embedding model
//! (arch/07). Sits strictly above the core: `dr-strange-core` never calls a
//! model and never sees an API key, and stays fully usable without this crate.
//!
//! Design rules (arch/07 §2): **proposals, not mutations** — the digest
//! pipeline returns a value the caller inspects and then explicitly writes;
//! **provenance on everything** written (source, model, run id); a minimal
//! provider abstraction ([`Chat`] + [`Embedder`]) with a plain-HTTP
//! OpenAI-compatible implementation and a deterministic mock for tests.
//! Entity resolution, once the open item here, is `reconcile` (model-free
//! folds) and `identity` (model-adjudicated containment) inside the digest.

mod ask;
mod digest;
pub mod document;
pub mod git;
mod identity;
mod openai;
pub mod preprocess;
mod preset;
mod provider;
mod reconcile;
mod refine;
mod vectorize;

pub use ask::{ASK_DEFAULT_ATTEMPTS, ASK_DEFAULT_LIMIT, ASK_MAX_LIMIT, AskOptions, AskResult, ask};
pub use digest::{
    ApplyStats, CandidateSource, DigestEdge, DigestMode, DigestNode, DigestOptions, DigestReport,
    DigestResult, ExistingEntity, PlaneCandidates, SOURCE_MARKER, digest, embeddable_text,
    entity_text, fact_text,
};
pub use document::to_markdown;
pub use identity::IdentityReport;
pub use openai::{CHAT_OMIT_ENV, OpenAiProvider, build_provider};
pub use preprocess::{
    BUILT_BY_PROP, ClaimedOnly, CommitDelta, DRIFT_PROP, FactsAndPlane, GitDir, Host, IgnorePolicy,
    IgnoreRule, LEDGER_PROP, LocalFiles, Manifest, PluginConfig, Plugins, Preprocessed,
    Preprocessor, SkipReason, Skipped, SyncStats, WalkReport, fold, git_dir, note_plugin_drift,
    owner_of, plugin_memory_bytes, record_built_by, record_ledger, resync, route_document,
    route_paths, route_repository, route_tree, stamp_run, sync_paths,
};
/// The official plugin catalog — data fetched from the extensions repository,
/// not a constant of this binary.
#[cfg(feature = "plugins")]
pub use preprocess::{
    CATALOG_DOWNLOAD_CAP, CATALOG_URL, CONTRACT_VERSION, Catalog, CatalogSource, Compat, Fetched,
    HOST_VERSION, OfficialPlugin, Pick, cached_catalog, load_catalog, load_catalog_within,
    refresh_cache,
};
/// Folding traced spans into service dependencies — see [`preprocess::traces`].
pub use preprocess::{
    DeclaredAs, Span, TracedServices, declared_services, fold_traces, merge_calls, openobserve,
    otlp,
};
/// Folding rollouts into `DeployEvent` nodes — see [`preprocess::deploys`].
pub use preprocess::{
    DeclaredForDeploys, DeployEvent, DeployEventId, DeployReport, DeploySource, DeployStatus,
    FoldedDeploys, WorkloadMatch, WorkloadRef, declared_for_deploys, fold_deploys,
    github_deployments, gitlab_deployments, k8s_rollouts, merge_deploy_event,
    update_recorded_deploys,
};
/// Importing a rollout export, from its text to the ops plane — see [`preprocess::deploys::import`].
pub use preprocess::{
    DeployFormat, DeployImport, DeployRead, DeployWritten, ImportedDeploys, import_deploys,
};
#[cfg(feature = "plugins")]
pub use preprocess::{
    ENV_PLUGIN_DEADLINE_SECS, ENV_PLUGIN_TOTAL_MEMORY_MB, InstalledPlugin, Limits, LivePlugins,
    PluginStore, StoreStamp, WasmPlugin,
};
/// Writing a tree's ops facts beside its code — see [`preprocess::ops`].
pub use preprocess::{
    OPS_PLANE_SUFFIX, OPS_PLUGINS, drop_dangling_ops, ops_facts, ops_plane_name, recorded_ops_edge,
    take_ops, take_ops_facts,
};
/// Reading a repository's history beside its code — see [`preprocess::repo`].
pub use preprocess::{PLANE_SUFFIX as GIT_PLANE_SUFFIX, REPO_PLUGIN, plane_name as git_plane_name};
/// Joining a scrape target to what answers at it — see [`preprocess::scrape`].
pub use preprocess::{ScrapeJoin, join_scrape_targets};
pub use preprocess::{WriteStats as GitWriteStats, write_history};
pub use preset::{
    ConfiguredProvider, PRESET_NAMES, ProviderPreset, WireProviderError, is_preset, preset,
    wire_provider,
};
pub use provider::{Chat, ChatReply, EmbedReply, Embedder, MockProvider, OutputTruncated};
pub use reconcile::ReconcileReport;
pub use refine::RefineReport;
pub use vectorize::{VectorizeStats, semantic_search, vectorize_plane};
