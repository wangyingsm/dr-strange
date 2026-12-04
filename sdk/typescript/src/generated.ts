// This file is GENERATED from crates/dr-strange-web/openrpc.json by codegen.mjs.
// Do not edit by hand — run `bun run codegen` to regenerate.
import { Client } from "./client";

/** Property map in the core JSON dialect: scalars map directly; {"$vector":[…]} is an embedding; {"$desc":…,"$value":…} is a described value. */
export type Properties = Record<string, unknown>;

/** A node reference: a numeric id or an external key. */
export type NodeRef = number | string;

export interface NodeRecord {
  id: number;
  external_key?: string | null;
  labels: Array<string>;
  properties: Properties;
  score?: number;
  match?: string;
}

export interface EdgeRecord {
  id: number;
  src: number;
  dst: number;
  type: string;
  properties: Properties;
  match?: string;
}

export interface Subgraph {
  nodes: Array<NodeRecord>;
  edges: Array<EdgeRecord>;
  total: number;
  truncated: boolean;
}

export interface FindResult {
  nodes: Array<NodeRecord>;
  edges: Array<EdgeRecord>;
  mode: "text" | "semantic";
  note?: string | null;
  scanned?: number;
  total?: number;
  truncated?: boolean;
}

export interface Deleted {
  deleted: boolean;
  id?: number;
}

export interface PlaneRef {
  id: number;
  name: string;
}

export interface PlaneCard {
  id: number;
  name: string;
  nodes: number;
  edges: number;
  properties?: Properties;
}

export interface DbStats {
  planes: number;
  nodes: number;
  edges: number;
  labels: number;
  edge_types: number;
  indexes: number;
  commit_seq: number;
  persistent: boolean;
  file_size?: number | null;
  rss_bytes?: number | null;
  plugin_bytes: number;
  maintenance_error?: string | null;
  retain_commits?: number | null;
}

/** A dr-strange server client — one method per JSON-RPC method. */
export class Drsg extends Client {
  /** This OpenRPC service description. (access: read) */
  rpcDiscover(): Promise<Record<string, unknown>> {
    return this._call("rpc.discover") as Promise<Record<string, unknown>>;
  }

  /** Plane/node/edge counts plus the on-disk file size when persistent. (access: read) */
  dbStats(): Promise<DbStats> {
    return this._call("db.stats") as Promise<DbStats>;
  }

  /** The soft-schema catalog rolled up across every plane. (access: read) */
  dbCatalog(): Promise<Record<string, unknown>> {
    return this._call("db.catalog") as Promise<Record<string, unknown>>;
  }

  /** Serve the planes of another database alongside this one's. Admin, and confined to the directory `[server] mount_root` grants; `as` prefixes the mount's plane names. (access: admin) */
  dbMount(params: { path: string; as?: string }): Promise<Record<string, unknown>> {
    return this._call("db.mount", params) as Promise<Record<string, unknown>>;
  }

  /** Stop serving a mount, releasing its database's lock (an absent name is a no-op). (access: admin) */
  dbUnmount(params: { name: string }): Promise<Record<string, unknown>> {
    return this._call("db.unmount", params) as Promise<Record<string, unknown>>;
  }

  /** What this instance serves: each mount with its path and planes, and every plane with the source tree it records. (access: read) */
  dbMounts(): Promise<Record<string, unknown>> {
    return this._call("db.mounts") as Promise<Record<string, unknown>>;
  }

  /** Installed preprocessor plugins — the same records `drsg plugin list --json` prints, so an agent reads one shape from either surface (ROADMAP §11). (access: read) */
  pluginList(): Promise<Array<{ name?: string; version?: string; file?: string; sha256?: string; source?: string; extensions?: Array<string> }>> {
    return this._call("plugin.list") as Promise<Array<{ name?: string; version?: string; file?: string; sha256?: string; source?: string; extensions?: Array<string> }>>;
  }

  /** The official plugin catalog, read from the extensions repository's catalog.json rather than compiled into this build — a plugin release needs no drsg release. Entries this build cannot run are returned tagged with why, not filtered out. Join against plugin.list to mark each installed/upgradable/absent. Cached for an hour; stale:true means the fetch failed and this is the last copy the store kept. (access: read) */
  pluginCatalog(): Promise<{ stale: boolean; schema?: number; source?: Record<string, unknown>; plugins: Array<{ name: string; version: string; claims: string; url: string; sha256: string; compat: string }> }> {
    return this._call("plugin.catalog") as Promise<{ stale: boolean; schema?: number; source?: Record<string, unknown>; plugins: Array<{ name: string; version: string; claims: string; url: string; sha256: string; compat: string }> }>;
  }

  /** Download, validate, hash-pin and store a plugin from an http(s) URL. Write-gated; the URL passes the same resolved-address network policy as every other fetch. Server-local paths are deliberately not accepted over RPC. (access: write) */
  pluginInstall(params: { url: string }): Promise<{ installed?: Record<string, unknown>; replaced?: string | null }> {
    return this._call("plugin.install", params) as Promise<{ installed?: Record<string, unknown>; replaced?: string | null }>;
  }

  /** Uninstall a plugin by name. Write-gated. (access: write) */
  pluginRemove(params: { name: string }): Promise<{ removed?: Record<string, unknown> }> {
    return this._call("plugin.remove", params) as Promise<{ removed?: Record<string, unknown> }>;
  }

  /** Every plane with its id, name, counts, and own properties. (access: read) */
  planeList(): Promise<Array<PlaneCard>> {
    return this._call("plane.list") as Promise<Array<PlaneCard>>;
  }

  /** Embed every node in a plane (incremental by meaning — unchanged texts are skipped) and ensure a vector index on `embedding` per label. Same engine as `drsg vectorize`; the provider key comes from the server's environment. (access: write) */
  planeVectorize(params: { plane: string; embed?: string; embed_model?: string; metric?: "cosine" | "dot" | "l2" }): Promise<{ embedded?: number; unique?: number; tokens?: number; current?: number; empty?: number; labels?: Array<string> }> {
    return this._call("plane.vectorize", params) as Promise<{ embedded?: number; unique?: number; tokens?: number; current?: number; empty?: number; labels?: Array<string> }>;
  }

  /** One plane's soft schema (labels, property descriptions, edge types, counts). (access: read) */
  planeCatalog(params: { plane: string }): Promise<Record<string, unknown>> {
    return this._call("plane.catalog", params) as Promise<Record<string, unknown>>;
  }

  /** One node by id or external key; null if absent. (access: read) */
  nodeGet(params: { plane: string; id?: number; key?: string; lean?: boolean }): Promise<NodeRecord | null> {
    return this._call("node.get", params) as Promise<NodeRecord | null>;
  }

  /** 1-hop expansion as {node, edge} id pairs. (access: read) */
  planeNeighbors(params: { plane: string; id: number; direction?: "out" | "in" | "both"; type?: string; as_of?: number; as_of_ms?: number; hydrate?: boolean; lean?: boolean }): Promise<Array<{ node?: number; edge?: number }>> {
    return this._call("plane.neighbors", params) as Promise<Array<{ node?: number; edge?: number }>>;
  }

  /** Time-travel window: oldest and latest commit sequences a read can be pinned to (native backend only). (access: read) */
  planeHistory(): Promise<{ oldest?: number; latest?: number }> {
    return this._call("plane.history") as Promise<{ oldest?: number; latest?: number }>;
  }

  /** Vector top-k over a property; returns scored node records. An omitted `metric` means the metric the indexes on the property were declared with (cosine only when none declares one, or they disagree); an unknown name is refused. `min_score` drops hits scoring below it before `k` is filled, so "the nearest, if anything is near enough" answers []. (access: read) */
  planeSearch(params: { plane: string; property: string; query: Array<number>; label?: string; k?: number; metric?: "cosine" | "dot" | "l2"; min_score?: number }): Promise<Array<NodeRecord>> {
    return this._call("plane.search", params) as Promise<Array<NodeRecord>>;
  }

  /** Run a serialized logical plan verbatim; returns scored rows. (access: read) */
  planeQuery(params: { plane: string; plan: Record<string, unknown>; as_of?: number; as_of_ms?: number }): Promise<Array<NodeRecord>> {
    return this._call("plane.query", params) as Promise<Array<NodeRecord>>;
  }

  /** Run a statement in the query language (openCypher subset). A read returns {nodes, edges, count}; a write (CREATE/MERGE/SET/REMOVE/DELETE) returns {write: true, ...change-counts}. Write-gated. (access: write) */
  planeCypher(params: { plane: string; query: string; embed?: string; params?: Record<string, unknown>; lean?: boolean }): Promise<Record<string, unknown>> {
    return this._call("plane.cypher", params) as Promise<Record<string, unknown>>;
  }

  /** Text (or semantic) search over the plane's nodes and edges. (access: read) */
  planeFind(params: { plane: string; q: string; limit?: number; semantic?: boolean; provider?: string; embed_model?: string; as_of?: number; as_of_ms?: number }): Promise<FindResult> {
    return this._call("plane.find", params) as Promise<FindResult>;
  }

  /** Run a graph algorithm (pagerank | components | shortest_path | louvain | toposort | cycles) over the plane or one label subset, read-only over a single snapshot. (access: read) */
  planeAlgo(params: { plane: string; algo: "pagerank" | "components" | "shortest_path" | "louvain" | "toposort" | "cycles"; label?: string; limit?: number; damping?: number; max_iters?: number; tolerance?: number; src?: number; dst?: number; dir?: "out" | "in" | "both"; weight?: string; max_levels?: number; min_gain?: number; edge_type?: string }): Promise<Record<string, unknown>> {
    return this._call("plane.algo", params) as Promise<Record<string, unknown>>;
  }

  /** Hybrid retrieval: fuse vector similarity, BM25 keyword, and graph-proximity channels into one ranking. Enable a channel by naming its property (vector_prop/keyword_prop) or setting graph_hops; the vector channel embeds q server-side. (access: read) */
  planeHybrid(params: { plane: string; q: string; label?: string; vector_prop?: string; keyword_prop?: string; metric?: "cosine" | "dot" | "l2"; graph_hops?: number; graph_decay?: number; w_vector?: number; w_keyword?: number; w_graph?: number; k?: number; candidates?: number; provider?: string; embed_model?: string }): Promise<Record<string, unknown>> {
    return this._call("plane.hybrid", params) as Promise<Record<string, unknown>>;
  }

  /** Natural-language query: an LLM turns the question into a read-only LogicalPlan, runs it (unless dry_run), and returns the generated plan plus result node records. With embed_provider, the model can call find_edge/find_entity embedding tools to ground the plan. Keys from the server env. (access: read) */
  planeAsk(params: { plane: string; question: string; dry_run?: boolean; max_attempts?: number; limit?: number; provider?: string; model?: string; embed_provider?: string; embed_model?: string }): Promise<Record<string, unknown>> {
    return this._call("plane.ask", params) as Promise<Record<string, unknown>>;
  }

  /** The search indexes declared on a plane (vector + keyword), so a client can offer only the channels that actually exist. (access: read) */
  planeIndexes(params: { plane: string }): Promise<Record<string, unknown>> {
    return this._call("plane.indexes", params) as Promise<Record<string, unknown>>;
  }

  /** Declare (and build) a search index on (label, property): a keyword (BM25) or vector (embedding) index. Idempotent. A vector index may declare `dim`, the width every vector in it must be. (access: admin) */
  indexEnsure(params: { plane: string; label: string; property: string; kind?: "keyword" | "vector"; metric?: "cosine" | "dot" | "l2"; language?: string; dim?: number }): Promise<Record<string, unknown>> {
    return this._call("index.ensure", params) as Promise<Record<string, unknown>>;
  }

  /** An initial canvas of nodes plus induced edges. `order` seeds the highest-ranked nodes rather than the first the scan reaches — a legible skeleton instead of an arbitrary sample — and returns the scores alongside, so a caller can size or weight by importance without a second call. (access: read) */
  graphSeed(params: { plane: string; label?: string; limit?: number; order?: "scan" | "degree" | "pagerank"; as_of?: number; as_of_ms?: number }): Promise<Subgraph> {
    return this._call("graph.seed", params) as Promise<Subgraph>;
  }

  /** Hub-safe 1-hop neighbourhood around a node: neighbour + connecting-edge records. (access: read) */
  graphExpand(params: { plane: string; id: number; direction?: "out" | "in" | "both"; type?: string; limit?: number; as_of?: number; as_of_ms?: number }): Promise<Subgraph> {
    return this._call("graph.expand", params) as Promise<Subgraph>;
  }

  /** Extract a node/edge proposal from text via the LLM (dry-run; spends provider credits). `mode` sets how much clean-up follows the extraction: `coarse` reconciles the label and edge-type vocabularies, `fine` (the default) also merges entities that name the same thing, `super` also re-reads every entity against all the passages mentioning it — most accurate, and ~15x the input token usage. (access: write) */
  digestRun(params: { plane: string; text: string; chat?: string; embed?: string; model?: string; embed_model?: string; source?: string; no_embed?: boolean; link?: boolean; concurrency?: number; chunk_chars?: number; mode?: "coarse" | "fine" | "super" }): Promise<Record<string, unknown>> {
    return this._call("digest.run", params) as Promise<Record<string, unknown>>;
  }

  /** Write a previously-computed proposal into the plane via the bulk path (no LLM call). A proposed key the plane already owns is skipped by default, since a distillation proposes every entity as new. (access: write) */
  digestWrite(params: { plane: string; nodes: Array<{ key: string; label?: string; labels?: Array<string>; extra_labels?: Array<string>; properties?: Record<string, unknown> }>; edges?: Array<{ src: string; type: string; dst: string; properties?: Record<string, unknown> }>; on_conflict?: "error" | "skip" | "update" }): Promise<{ nodes_written?: number; edges_written?: number; nodes_skipped?: number; skipped_keys?: Array<string>; nodes_updated?: number; updated_keys?: Array<string> }> {
    return this._call("digest.write", params) as Promise<{ nodes_written?: number; edges_written?: number; nodes_skipped?: number; skipped_keys?: Array<string>; nodes_updated?: number; updated_keys?: Array<string> }>;
  }

  /** Import a rollout export into `<plane>_ops`, as `drsg ops deploys` does: one `DeployEvent` per rollout, joined to its workload, its images and the rollout it replaced. A dry run unless `apply`; importing the same export twice writes nothing new, and a rollout already recorded takes the status its source changed. Write-gated; creates the ops plane when the tree declared none. (access: write) */
  opsDeploys(params: { plane: string; format: "k8s" | "github" | "gitlab" | "generic"; export: string; environment?: string; project?: string; workload?: string; apply?: boolean }): Promise<{ plane?: string; read?: Record<string, unknown>; folded?: Record<string, unknown>; written?: unknown | null; text?: string }> {
    return this._call("ops.deploys", params) as Promise<{ plane?: string; read?: Record<string, unknown>; folded?: Record<string, unknown>; written?: unknown | null; text?: string }>;
  }

  /** Add a node with an optional stable external key and labels. (access: write) */
  nodeCreate(params: { plane: string; key?: string; labels?: Array<string>; properties?: Properties }): Promise<NodeRecord> {
    return this._call("node.create", params) as Promise<NodeRecord>;
  }

  /** Patch a node: `set`/`unset` its properties, and `labels` (when present) replaces its label set. (access: write) */
  nodeUpdate(params: { plane: string; id?: number; key?: string; set?: Properties; unset?: Array<string>; labels?: Array<string> }): Promise<NodeRecord> {
    return this._call("node.update", params) as Promise<NodeRecord>;
  }

  /** Delete a node and cascade to its incident edges. (access: write) */
  nodeDelete(params: { plane: string; id?: number; key?: string }): Promise<Deleted> {
    return this._call("node.delete", params) as Promise<Deleted>;
  }

  /** Add a directed edge between two existing nodes (each named by id or key). (access: write) */
  edgeCreate(params: { plane: string; src: NodeRef; dst: NodeRef; type: string; properties?: Properties }): Promise<EdgeRecord> {
    return this._call("edge.create", params) as Promise<EdgeRecord>;
  }

  /** Patch an edge: `set`/`unset` its properties, and `type` (when present) changes its type. (access: write) */
  edgeUpdate(params: { plane: string; edge: number; set?: Properties; unset?: Array<string>; type?: string }): Promise<EdgeRecord> {
    return this._call("edge.update", params) as Promise<EdgeRecord>;
  }

  /** Delete one edge. (access: write) */
  edgeDelete(params: { plane: string; edge: number }): Promise<Deleted> {
    return this._call("edge.delete", params) as Promise<Deleted>;
  }

  /** Make a new, empty plane. (access: admin) */
  planeCreate(params: { name: string; properties?: Properties }): Promise<PlaneRef> {
    return this._call("plane.create", params) as Promise<PlaneRef>;
  }

  /** Rename an existing plane. (access: admin) */
  planeRename(params: { plane: string; to: string }): Promise<PlaneRef> {
    return this._call("plane.rename", params) as Promise<PlaneRef>;
  }

  /** Replace a plane's own property map. (access: admin) */
  planeSetProps(params: { plane: string; properties: Properties }): Promise<Record<string, unknown>> {
    return this._call("plane.set_props", params) as Promise<Record<string, unknown>>;
  }

  /** Drop a plane and everything on it (the startup plane cannot be dropped). (access: admin) */
  planeDelete(params: { plane: string }): Promise<Deleted> {
    return this._call("plane.delete", params) as Promise<Deleted>;
  }

  /** Record a plane this one may ask: one on this instance, or one another drsg serves. (access: admin) */
  planeAttach(params: { plane: string; name: string; url?: string; as?: string; both?: boolean }): Promise<Record<string, unknown>> {
    return this._call("plane.attach", params) as Promise<Record<string, unknown>>;
  }

  /** Forget an attachment by the name it was made under (an absent name is a no-op). (access: admin) */
  planeDetach(params: { plane: string; name: string }): Promise<Record<string, unknown>> {
    return this._call("plane.detach", params) as Promise<Record<string, unknown>>;
  }

  /** What a plane attaches, as recorded; nothing is contacted. (access: read) */
  planeAttachments(params: { plane: string }): Promise<Record<string, unknown>> {
    return this._call("plane.attachments", params) as Promise<Record<string, unknown>>;
  }
}
