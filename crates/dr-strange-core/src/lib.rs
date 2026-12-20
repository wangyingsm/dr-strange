//! dr-strange-core — AI-native embedded graph database.
//!
//! Layer map (see `arch/` for the design docs):
//! - [`storage`] — graph encoding over the `StorageEngine` trait (arch/01)
//! - [`cache`]   — decoded-object cache between storage and computation (arch/02)
//! - [`compute`] — logical plans, executor, hybrid search, catalog (arch/03)
//! - [`api`]     — public surface: `Database`, `PlaneHandle`, query builder (arch/04)
//! - [`instance`] — the databases one process serves, its own and its mounts (arch/09)
//!
//! Planes (arch/09) are a data-model primitive and appear at every layer.

pub mod api;
pub use api::cache;
pub mod attach;
#[cfg(feature = "json")]
pub mod compact;
pub mod compute;
pub mod error;
pub mod index;
pub mod instance;
#[cfg(feature = "json")]
pub mod json;
pub mod keyword;
#[cfg(test)]
mod lean_oracle;
#[cfg(feature = "json")]
pub mod ops;
#[cfg(feature = "json")]
pub mod rev;
pub mod storage;
pub mod text;
pub mod time;
#[cfg(feature = "json")]
pub mod touched;
pub mod types;

/// Time-travel address (ROADMAP §4) — only the native LSM backend keeps the
/// prior versions AS OF needs, so the type ships only with `native-backend`.
#[cfg(feature = "native-backend")]
pub use api::AsOf;
pub use api::{
    AlgoBuilder, Change, ChangeKind, ChangeOp, ChangeSet, Database, HybridBuilder, PlaneHandle,
    QueryBuilder, SnapshotStats, VectorIndexInfo, WriteTxn,
};
pub use compute::{
    Agg, AggFunc, Algo, Binding, BindingNeed, CatalogSnapshot, Connection, CyclesOptions,
    EdgeTypeStats, Expr, GraphChannel, HybridHit, HybridSpec, HybridWeights, KeywordChannel,
    LabelStats, LogicalPlan, LouvainOptions, NodeRef, PageRankOptions, Path, ProjExpr, ProjItem,
    Projection, PropStats, Row, ShortestPathOptions, SortKey, Source, Step, Table, TopoNode,
    TopoOrder, TopoSortOptions, TupleSortKey, ValueType, VectorChannel, at_edge, at_node, distance,
    edge_dir, edge_type, edge_value, ep, external_key, has_label, hops, lit, node_id, p, score,
    similarity,
};
pub use error::{Error, Result};
pub use instance::{Instance, Mount, Mounted, Mounting, Served, Serving, Unmounted};
pub use storage::graph::{BulkEdge, BulkEdgeById, BulkNode, BulkStats, OnConflict};
/// What an open does with a WAL damaged before its end — native-only, as is
/// the WAL it describes.
#[cfg(feature = "native-backend")]
pub use storage::native::WalRecovery;
pub use storage::vector::{IndexWidth, Metric};
/// Replication wire types (`serve --follow`, arch/01 §9) — ship regardless of
/// backend feature; only [`Database::apply_replicated`]/[`Database::on_wal_commit`]
/// (native-only) actually produce or consume them.
pub use storage::{ReplicatedBatch, ReplicatedOp};
pub use text::{Analyzer, Language};
pub use types::{
    Dir, EXPIRES_AT, EdgeId, EdgeRecord, Neighbor, NodeId, NodeRecord, PlaneId, PropDesc,
    PropValue, Properties, QueryRecord,
};
