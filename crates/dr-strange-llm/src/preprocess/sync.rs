//! Folding one commit into a plane (ROADMAP §11's watch mode).
//!
//! A digest reads a tree once; a watched repository changes in commits. This
//! module reconciles the plane against the tree — **facts only, no model call
//! ever**: files run through the same plugin router a digest uses.
//!
//! **Every fold routes the whole tree, and applies only the diff.** Cross-file
//! resolution is global by nature — a call in `a.rs` binds to a declaration
//! in `b.rs` — so assembling just the files one commit touched produces facts
//! a whole-tree digest would not (stand-ins where declarations exist, missed
//! rebinds where they moved). Routing everything makes a fold-built plane
//! converge on the digest-built one *by construction*; the commit's delta
//! only tells the caller what to log. The price is parse time proportional to
//! the tree, paid off-thread by the watch loop; a partial-parse cache behind
//! the plugin contract can cut it later without changing what lands.
//!
//! What lands is a diff against the plane's **parser-owned** nodes — those
//! stamped `_generated_by` by one of the routed plugins. Model-extracted
//! entities, document digests and their links are never touched:
//!
//! 1. a parser node whose facts vanished is **deleted** (incident edges
//!    cascade — a call to a deleted function ought to dangle and drop);
//! 2. a node whose facts changed is **patched in place**: content properties
//!    written through, provenance restamped, `_`-reserved and vector-valued
//!    properties (embeddings, pipeline bookkeeping) left standing — and its
//!    incident edges with them;
//! 3. a node whose labels changed is **replaced** (delete + re-create), with
//!    incoming edges from unowned sources snapshotted and re-attached by key,
//!    and `_`/vector properties carried over;
//! 4. new facts are **bulk-loaded**; a fact key the plane holds on an unowned
//!    node (a document's, a model's) is skipped rather than shadowed;
//! 5. fact edges are diffed the same way, between parser-owned endpoints:
//!    missing ones created, no-longer-asserted ones deleted, changed ones
//!    replaced. An unchanged node's unchanged edges are never rewritten.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use dr_strange_core::{BulkEdge, BulkNode, Database, Dir, EdgeId, PropDesc, PropValue, Properties};

use super::{Host, Plugins, route_paths, stamp_run};

#[cfg(test)]
mod lean_tests;

/// What one [`sync_paths`] call did — the summary a watch loop logs.
#[derive(Debug, Default)]
pub struct SyncStats {
    pub nodes_deleted: usize,
    pub nodes_loaded: usize,
    /// Nodes whose facts changed and were updated in place, embeddings and
    /// incident edges left standing.
    pub nodes_patched: usize,
    /// Fact keys skipped because the plane holds them on a node no parser
    /// owns (a document's or a model's — shadowing it would steal the key).
    pub nodes_skipped: usize,
    pub edges_written: usize,
    /// Fact edges dropped because an endpoint key resolved to nothing.
    pub edges_dropped: usize,
    /// Stale parser edges removed because no fact asserts them any more.
    pub edges_deleted: usize,
    /// Incoming edges from unowned sources re-attached after a replace.
    pub edges_reattached: usize,
    /// Prose the router produced and this sync deliberately did not spend a
    /// model call on — counted so a thin update is explainable.
    pub prose_chars: usize,
    pub notes: Vec<String>,
}

/// An incoming edge preserved across a replace: the unowned source node by
/// id, the replaced target by key.
struct SavedEdge {
    src: dr_strange_core::NodeId,
    dst_key: String,
    ty: String,
    props: Properties,
}

/// The files one commit touched, repo-root-relative — what the caller logs
/// and records its sync point against. The fold itself reconciles the whole
/// tree (see the module docs for why).
#[derive(Debug, Default, Clone)]
pub struct CommitDelta {
    /// Paths whose current content should be believed (added, modified,
    /// rename targets).
    pub changed: Vec<String>,
    /// Paths that no longer exist (including rename sources).
    pub deleted: Vec<String>,
}

/// A property map reduced to what the parser actually said: `_`-reserved
/// entries are pipeline provenance (`_run` changes every fold) and vectors
/// are the embedder's — neither makes two facts different.
fn content_of(props: &Properties) -> BTreeMap<&str, &PropValue> {
    props
        .iter()
        .filter(|(k, d)| !k.starts_with('_') && !matches!(d.value, PropValue::Vector(_)))
        .map(|(k, d)| (k.as_str(), &d.value))
        .collect()
}

/// Reconcile the tree behind `host` into `plane_name`.
///
/// `delta` is accepted and not read: the fold reconciles the whole tree
/// (the module docs say why — a parser's facts for one file depend on
/// others), and the delta is what the caller logs and records its sync
/// point against. It stays in the signature so that a future partial
/// re-route is a change inside this function and not to every caller.
pub fn sync_paths(
    db: &Database,
    plane_name: &str,
    host: &dyn Host,
    _delta: &CommitDelta,
    plugins: &Plugins,
    source: &str,
    run_id: &str,
) -> Result<SyncStats> {
    let routed = routed_facts(host, plugins, source, run_id)?;
    apply_with_ops(db, plane_name, plugins, routed)
}

/// Reconcile `routed` into `plane_name`, with the ops readers' facts going to
/// the plane beside it (`<name>_ops`, `arch/10-ops.md` §2).
///
/// One function rather than one per caller: a fold and a `--force` rebuild
/// must put a workload in the same plane, or the verb that reads it finds half
/// a topology and cannot tell that is what it found.
///
/// The ops side gets the same reconciliation the code side gets, not an
/// append: a compose file deleted from the tree has to take its services with
/// it. That also migrates a plane digested before this existed — those ops
/// nodes are now absent from the code plane's facts, so the same pass that
/// writes them to `<name>_ops` removes them from `<name>`.
fn apply_with_ops(
    db: &Database,
    plane_name: &str,
    plugins: &Plugins,
    mut routed: Routed,
) -> Result<SyncStats> {
    let mut ops = super::ops::take_ops_facts(&mut routed.facts);
    let mut stats = apply_routed(db, plane_name, plugins, routed)?;

    let ops_plane = super::ops::plane_name(plane_name);
    let held = db.plane(&ops_plane).is_ok();
    // Before the write, because the join reads the plane as it stands and the
    // facts it is about to gain — and because the edges it draws are reconciled
    // with the rest rather than appended behind them.
    let joined = super::scrape::join(
        &mut ops.nodes,
        &mut ops.edges,
        db.plane(&ops_plane).ok().as_ref(),
    )?;
    if joined.any() {
        stats.notes.push(format!(
            "ops: {} scrape target(s) joined by name, {} ambiguous, {} unmatched",
            joined.matched, joined.ambiguous, joined.unmatched
        ));
    }
    // A tree with no manifests leaves no empty plane behind; one that had them
    // before is still reconciled, so the last manifest leaving empties it.
    if !held && ops.nodes.is_empty() && ops.edges.is_empty() {
        return Ok(stats);
    }
    if !held {
        db.create_plane(&ops_plane, Properties::new())?;
    }
    let ops_stats = apply_routed(
        db,
        &ops_plane,
        plugins,
        Routed {
            facts: ops,
            prose_chars: 0,
            notes: Vec::new(),
        },
    )?;
    stats.notes.push(format!(
        "ops: {} node(s), {} edge(s) written and {} removed in plane `{ops_plane}`",
        ops_stats.nodes_loaded, ops_stats.edges_written, ops_stats.nodes_deleted
    ));
    // Counted into the fold's totals, because they are what this fold wrote;
    // the note above says which plane they went to.
    stats.nodes_loaded += ops_stats.nodes_loaded;
    stats.nodes_patched += ops_stats.nodes_patched;
    stats.nodes_deleted += ops_stats.nodes_deleted;
    stats.edges_written += ops_stats.edges_written;
    stats.edges_deleted += ops_stats.edges_deleted;
    stats.edges_dropped += ops_stats.edges_dropped;
    Ok(stats)
}

/// The whole tree's facts, before any plane is touched — so that a parser that
/// fails takes nothing with it.
struct Routed {
    facts: crate::Preprocessed,
    prose_chars: usize,
    notes: Vec<String>,
}

/// List the tree and route every file through the plugins. Reads only: the
/// database is not opened here, which is what lets [`resync`] find out whether
/// a rebuild can succeed before it drops the plane it would replace.
///
/// Does what [`super::route_tree`] does and keeps the context on each failure,
/// because "routing the tree: plugin `x` trapped" is the whole diagnosis when a
/// parser dies on input its author never saw.
fn routed_facts(host: &dyn Host, plugins: &Plugins, source: &str, run_id: &str) -> Result<Routed> {
    let all = host.list("").context("listing the tree")?;
    let mut facts = route_paths(host, all, None, plugins).context("routing the tree")?;
    stamp_run(&mut facts, source, run_id);
    let prose_chars = facts.prose.chars().count();
    let notes = std::mem::take(&mut facts.report.notes);
    Ok(Routed {
        facts,
        prose_chars,
        notes,
    })
}

/// The asserted edges whose endpoints both resolve, as bulk rows. An edge
/// naming a key that resolved to nothing is counted, not written: a dangling
/// endpoint would be a lie about what the tree says.
fn loadable_edges<'a>(
    asserted: &'a [&crate::digest::DigestEdge],
    resolves: &dyn Fn(&str) -> Result<bool>,
    stats: &mut SyncStats,
) -> Result<Vec<BulkEdge<'a>>> {
    let mut edges = Vec::new();
    for edge in asserted {
        if resolves(&edge.src)? && resolves(&edge.dst)? {
            edges.push(BulkEdge {
                src_key: &edge.src,
                dst_key: &edge.dst,
                ty: &edge.ty,
                props: edge.props.clone(),
            });
        } else {
            stats.edges_dropped += 1;
        }
    }
    Ok(edges)
}

/// Reconcile already-routed facts into `plane_name`, which must exist.
fn apply_routed(
    db: &Database,
    plane_name: &str,
    plugins: &Plugins,
    routed: Routed,
) -> Result<SyncStats> {
    let Routed {
        facts,
        prose_chars,
        notes,
    } = routed;
    let mut stats = SyncStats {
        prose_chars,
        notes,
        ..Default::default()
    };

    let plane = db.plane(plane_name)?;

    let stored = owned_nodes(&plane, plugins)?;

    // The tree's facts, one node per key.
    let mut fresh: BTreeMap<&str, &crate::digest::DigestNode> = BTreeMap::new();
    for fact in &facts.nodes {
        fresh.entry(fact.key.as_str()).or_insert(fact);
    }

    let Classified {
        creates,
        patches,
        replaced,
        deleted,
    } = classify_nodes(&plane, &fresh, &stored, &mut stats)?;

    let ids: BTreeMap<dr_strange_core::NodeId, &str> =
        stored.iter().map(|(k, n)| (n.id, k.as_str())).collect();
    let mut standing = standing_edges(&plane, &stored, &ids)?;

    let batch_keys: BTreeSet<&str> = creates.iter().map(|f| f.key.as_str()).collect();
    // An endpoint resolves in the batch, or on a plane node this fold is not
    // about to delete.
    let resolves = |key: &str| -> Result<bool> {
        if batch_keys.contains(key) {
            return Ok(true);
        }
        if deleted.contains(key) {
            return Ok(false);
        }
        Ok(plane.node_by_key(key)?.is_some())
    };

    let (edge_creates, edge_deletes) =
        diff_edges(&facts.edges, &mut standing, &deleted, &replaced, &mut stats);

    let saved = save_unowned_incoming(&plane, &replaced, &stored, &ids)?;

    // ---- apply, atomically ------------------------------------------------
    let mut txn = plane.write()?;
    for key in deleted.iter().chain(replaced.iter()) {
        txn.delete_node(stored[*key].id)?; // incident edges cascade
    }
    stats.nodes_deleted = deleted.len() + replaced.len();

    apply_patches(&mut txn, &patches, &stored)?;
    stats.nodes_patched = patches.len();

    for id in edge_deletes {
        if plane.edge(id)?.is_some() {
            txn.delete_edge(id)?;
        }
    }

    let label_slots: Vec<Vec<&str>> = creates
        .iter()
        .map(|fact| {
            std::iter::once(fact.label.as_str())
                .chain(fact.extra_labels.iter().map(String::as_str))
                .collect()
        })
        .collect();
    let nodes: Vec<BulkNode> = creates
        .iter()
        .zip(&label_slots)
        .map(|(fact, labels)| BulkNode {
            external_key: Some(&fact.key),
            labels,
            props: fact.props.clone(),
        })
        .collect();
    let edges = loadable_edges(&edge_creates, &resolves, &mut stats)?;
    stats.nodes_loaded = nodes.len();
    stats.edges_written = edges.len();
    let loaded = txn.bulk_load(nodes, edges)?;

    let reloaded = Reloaded {
        new_ids: creates
            .iter()
            .enumerate()
            .map(|(i, fact)| {
                (
                    fact.key.as_str(),
                    dr_strange_core::NodeId(loaded.node_start + i as u64),
                )
            })
            .collect(),
        asserted: &edge_creates,
        fresh: &fresh,
        stored: &stored,
        replaced: &replaced,
        saved: &saved,
    };
    reattach(&mut txn, &plane, &reloaded, &mut stats)?;
    txn.commit()?;
    Ok(stats)
}

/// The plane's parser-owned nodes: keyed, and stamped by a plugin this router
/// carries (matched by name, so a version bump still owns its older nodes).
/// Everything else — model entities, document pages — is outside this fold's
/// authority, and a keyless node was never a parser's.
fn owned_nodes(
    plane: &dr_strange_core::PlaneHandle<'_>,
    plugins: &Plugins,
) -> Result<BTreeMap<String, dr_strange_core::NodeRecord>> {
    let manifests = plugins.manifests();
    let owners: BTreeSet<&str> = manifests.iter().map(|m| m.name.as_str()).collect();
    let mut stored = BTreeMap::new();
    for node in plane.query().scan_all().nodes()? {
        let Some(key) = node.external_key.clone() else {
            continue;
        };
        let owned = matches!(
            node.properties.get("_generated_by").map(|d| &d.value),
            Some(PropValue::Str(g)) if owners.contains(g.split('@').next().unwrap_or(g))
        );
        if owned {
            stored.insert(key, node);
        }
    }
    Ok(stored)
}

/// What the fold decided about each keyed node.
struct Classified<'a> {
    /// New nodes, and the replacements for nodes whose label set changed.
    creates: Vec<&'a crate::digest::DigestNode>,
    patches: Vec<(dr_strange_core::NodeId, &'a crate::digest::DigestNode)>,
    /// Keys being re-created rather than patched: a label set cannot be
    /// edited in place, so the node goes and comes back.
    replaced: BTreeSet<&'a str>,
    /// Owned keys the tree no longer asserts.
    deleted: BTreeSet<&'a str>,
}

fn classify_nodes<'a>(
    plane: &dr_strange_core::PlaneHandle<'_>,
    fresh: &BTreeMap<&'a str, &'a crate::digest::DigestNode>,
    stored: &'a BTreeMap<String, dr_strange_core::NodeRecord>,
    stats: &mut SyncStats,
) -> Result<Classified<'a>> {
    let mut c = Classified {
        creates: Vec::new(),
        patches: Vec::new(),
        replaced: BTreeSet::new(),
        deleted: BTreeSet::new(),
    };
    for (key, fact) in fresh {
        match stored.get(*key) {
            None => {
                if plane.node_by_key(key)?.is_some() {
                    stats.nodes_skipped += 1; // an unowned node holds the key
                } else {
                    c.creates.push(fact);
                }
            }
            Some(node) => {
                let mut want: Vec<&str> = std::iter::once(fact.label.as_str())
                    .chain(fact.extra_labels.iter().map(String::as_str))
                    .collect();
                want.sort_unstable();
                let mut have: Vec<&str> = node.labels.iter().map(String::as_str).collect();
                have.sort_unstable();
                if want != have {
                    c.replaced.insert(key);
                    c.creates.push(fact);
                } else if content_of(&fact.props) != content_of(&node.properties) {
                    c.patches.push((node.id, fact));
                }
            }
        }
    }
    for key in stored.keys() {
        if !fresh.contains_key(key.as_str()) {
            c.deleted.insert(key);
        }
    }
    Ok(c)
}

/// What the tree asserts against what the plane already holds: the edges to
/// write, and the ones to take away.
///
/// `standing` is drained as it goes, so whatever remains was asserted by no
/// fact — and goes too, unless one of its endpoints is being deleted or
/// replaced, in which case the node cascade owns it and a second delete would
/// only double-count.
#[allow(clippy::type_complexity)]
fn diff_edges<'a>(
    facts: &'a [crate::digest::DigestEdge],
    standing: &mut BTreeMap<(String, String, String), (EdgeId, Properties)>,
    deleted: &BTreeSet<&str>,
    replaced: &BTreeSet<&str>,
    stats: &mut SyncStats,
) -> (Vec<&'a crate::digest::DigestEdge>, Vec<EdgeId>) {
    let cascades = |src: &str, dst: &str| {
        [src, dst]
            .into_iter()
            .any(|k| deleted.contains(k) || replaced.contains(k))
    };
    let mut seen: BTreeSet<(&str, &str, &str)> = BTreeSet::new();
    let mut creates: Vec<&crate::digest::DigestEdge> = Vec::new();
    let mut deletes: Vec<EdgeId> = Vec::new();
    for edge in facts {
        if !seen.insert((&edge.src, &edge.dst, &edge.ty)) {
            continue; // the same assertion twice in one batch is one fact
        }
        match standing.remove(&(edge.src.clone(), edge.ty.clone(), edge.dst.clone())) {
            // Standing on a node this fold deletes: the cascade takes the old
            // copy, so the one the tree still asserts is written again.
            Some(_) if cascades(&edge.src, &edge.dst) => creates.push(edge),
            // Asserted and standing with the same content: nothing to do.
            Some((_, props)) if content_of(&props) == content_of(&edge.props) => {}
            // Standing but different (a call site moved lines, a resolution
            // strategy changed): replace it.
            Some((id, _)) => {
                deletes.push(id);
                creates.push(edge);
            }
            None => creates.push(edge),
        }
    }
    for ((src, _, dst), (id, _)) in standing.iter() {
        if !cascades(src, dst) {
            deletes.push(*id);
            stats.edges_deleted += 1;
        }
    }
    (creates, deletes)
}

/// Content written through — the parser's word replaces the old. The
/// `_`-reserved extras the pipeline added (embedding bookkeeping) and any
/// vectors are left standing, because the parser does not own them.
fn apply_patches(
    txn: &mut dr_strange_core::WriteTxn<'_>,
    patches: &[(dr_strange_core::NodeId, &crate::digest::DigestNode)],
    stored: &BTreeMap<String, dr_strange_core::NodeRecord>,
) -> Result<()> {
    for (id, fact) in patches {
        let old = &stored[fact.key.as_str()];
        for (k, d) in &old.properties {
            let stale = !k.starts_with('_')
                && !matches!(d.value, PropValue::Vector(_))
                && !fact.props.contains_key(k);
            if stale {
                txn.remove_prop(*id, k)?;
            }
        }
        for (k, d) in &fact.props {
            if old.properties.get(k).map(|o| &o.value) != Some(&d.value) {
                txn.set_prop(*id, k, d.clone())?;
            }
        }
    }
    Ok(())
}

/// The stored universe: edges between parser-owned endpoints. A model's link
/// *into* a parser node has an unowned source and is never here.
#[allow(clippy::type_complexity)]
fn standing_edges(
    plane: &dr_strange_core::PlaneHandle<'_>,
    stored: &BTreeMap<String, dr_strange_core::NodeRecord>,
    ids: &BTreeMap<dr_strange_core::NodeId, &str>,
) -> Result<BTreeMap<(String, String, String), (EdgeId, Properties)>> {
    let mut standing = BTreeMap::new();
    for (key, node) in stored {
        for n in plane.neighbors(node.id, Dir::Out, None)? {
            let Some(dst_key) = ids.get(&n.node) else {
                continue;
            };
            if let Some(edge) = plane.edge(n.edge)? {
                standing.insert(
                    (key.clone(), edge.ty, dst_key.to_string()),
                    (n.edge, edge.properties),
                );
            }
        }
    }
    Ok(standing)
}

/// Unowned incoming edges of the nodes about to be replaced, snapshotted
/// before the delete cascades them away — a model's link into a symbol should
/// survive the symbol being re-parsed.
fn save_unowned_incoming(
    plane: &dr_strange_core::PlaneHandle<'_>,
    replaced: &BTreeSet<&str>,
    stored: &BTreeMap<String, dr_strange_core::NodeRecord>,
    ids: &BTreeMap<dr_strange_core::NodeId, &str>,
) -> Result<Vec<SavedEdge>> {
    let mut saved = Vec::new();
    for key in replaced {
        let node = &stored[*key];
        for n in plane.neighbors(node.id, Dir::In, None)? {
            if ids.contains_key(&n.node) {
                continue; // parser-owned source: the edge diff owns it
            }
            if let Some(edge) = plane.edge(n.edge)? {
                saved.push(SavedEdge {
                    src: edge.src,
                    dst_key: key.to_string(),
                    ty: edge.ty,
                    props: edge.properties,
                });
            }
        }
    }
    Ok(saved)
}

/// What the bulk load just wrote, and what stood there before — all that
/// [`reattach`] needs to restore a replaced node without a second commit.
struct Reloaded<'a> {
    /// Key → the id the load gave it. A bulk load numbers its nodes
    /// `node_start + i` in the order given, so these are known before the
    /// commit, which is what lets the re-attach share the transaction.
    new_ids: BTreeMap<&'a str, dr_strange_core::NodeId>,
    /// The edges this fold asserts, for telling a saved edge the load already
    /// carries from one that has to be re-created.
    asserted: &'a [&'a crate::digest::DigestEdge],
    /// The tree's facts, one per key: what a replaced node's kept properties
    /// are checked against.
    fresh: &'a BTreeMap<&'a str, &'a crate::digest::DigestNode>,
    /// The plane's parser-owned nodes as they stood before this fold.
    stored: &'a BTreeMap<String, dr_strange_core::NodeRecord>,
    /// Keys whose node this fold deleted and re-created.
    replaced: &'a BTreeSet<&'a str>,
    /// Unowned incoming edges saved off the replaced nodes.
    saved: &'a [SavedEdge],
}

/// Re-attach the saved edges and carry the kept properties over, in the *same*
/// transaction as the load.
///
/// The re-created nodes are addressable before the commit, so a reader never
/// sees a replaced node without the edges and vectors it had — and a crash
/// between two commits cannot leave it that way for good.
fn reattach(
    txn: &mut dr_strange_core::WriteTxn<'_>,
    plane: &dr_strange_core::PlaneHandle<'_>,
    r: &Reloaded<'_>,
    stats: &mut SyncStats,
) -> Result<()> {
    // A saved edge the facts also assert this fold is already in the load: its
    // source key is a standing node whose id is the one we saved from.
    let asserted = |edge: &SavedEdge| -> Result<bool> {
        for fact in r.asserted {
            if fact.dst != edge.dst_key || fact.ty != edge.ty {
                continue;
            }
            if plane
                .node_by_key(&fact.src)?
                .is_some_and(|n| n.id == edge.src)
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    for edge in r.saved {
        let Some(&dst) = r.new_ids.get(edge.dst_key.as_str()) else {
            continue; // the symbol vanished; the dangling assertion goes too
        };
        if asserted(edge)? {
            continue;
        }
        txn.create_edge(edge.src, dst, &edge.ty, edge.props.clone())?;
        stats.edges_reattached += 1;
    }
    for key in r.replaced {
        let node = &r.stored[*key];
        let (Some(&new), Some(fact)) = (r.new_ids.get(key), r.fresh.get(key)) else {
            continue;
        };
        for (prop_key, prop) in &node.properties {
            let keep = (prop_key.starts_with('_') || matches!(prop.value, PropValue::Vector(_)))
                && !fact.props.contains_key(prop_key);
            if keep {
                txn.set_prop(new, prop_key, prop.clone())?;
            }
        }
    }
    Ok(())
}

/// Rebuild `plane_name` from scratch: drop it, re-create it, and reconcile
/// the whole tree into the empty plane — `serve watch --force`.
///
/// [`sync_paths`] already routes the whole tree, so this differs only in
/// starting clean: embeddings, model prose and anything else a digest added
/// are dropped with the plane and return on the next digest/vectorize.
///
/// The tree is routed *before* the plane is dropped. A parser that fails — or
/// traps, which a wasm plugin can do on input the author never saw — then
/// leaves the graph that was there standing, instead of replacing it with an
/// empty one nothing can rebuild.
pub fn resync(
    db: &Database,
    plane_name: &str,
    host: &dyn Host,
    plugins: &Plugins,
    source: &str,
    run_id: &str,
) -> Result<SyncStats> {
    let routed = routed_facts(host, plugins, source, run_id)?;
    // The plane's own properties outlive its contents. An attachment is one —
    // `plane.attach` records it here, not in a side table — and so is whatever
    // `plane.set_props` wrote. They describe the plane rather than the facts
    // in it, and dropping them silently detached every graph this one could
    // reach. Read before the drop, and propagated rather than defaulted: a map
    // this cannot read is not one it may discard.
    let mut props = match db.plane(plane_name) {
        Ok(plane) => {
            let kept = plane.properties()?;
            db.drop_plane(plane.id())?;
            kept
        }
        Err(_) => Properties::new(),
    };
    // The marker goes on in the same call that creates the plane: a plane that
    // is empty *and* silent about why is the window this closes, so there must
    // not be an instant where one exists without the other. Cleared below only
    // on success — a rebuild that dies halfway leaves a plane that really is
    // incomplete, and the marker is then exactly the right thing to find. The
    // provenance and sync-point properties carried over above are rewritten by
    // the rebuild before it clears the marker, so nothing reads them as this
    // plane's while it still says it is being rebuilt.
    props.insert(
        dr_strange_core::compact::REBUILDING_PROP.into(),
        PropDesc::described(
            "unix time this plane's rebuild started; absent once it finished",
            PropValue::Int(now_unix()),
        ),
    );
    db.create_plane(plane_name, props)?;
    let stats = apply_with_ops(db, plane_name, plugins, routed)?;
    // Before the marker comes off: a plane that is finished must already say
    // what built it, or a reader between the two sees a complete graph with no
    // provenance and cannot tell whether it predates a plugin change (#39).
    super::ledger::record_built_by(db, plane_name, &plugins.manifests())?;
    // And the ops plane beside it, when the tree left one. It comes out of the
    // same pass over the same plugin set, so it carries the same stamp — and
    // without one, a reader of `<name>_ops` had no provenance at all and the
    // drift check could not say whether those facts predate a change to the
    // Compose, Kubernetes or Terraform reader that produced them. Here rather
    // than where the facts are written, for the reason the code plane's stamp
    // is here: a fold must not move it, or it would claim the whole plane had
    // been reparsed when one commit's files had.
    let ops_plane = super::ops::plane_name(plane_name);
    if db.plane(&ops_plane).is_ok() {
        super::ledger::record_built_by(db, &ops_plane, &plugins.manifests())?;
    }
    let plane = db.plane(plane_name)?;
    let mut props = plane.properties()?;
    props.remove(dr_strange_core::compact::REBUILDING_PROP);
    plane.set_properties(props)?;
    Ok(stats)
}

/// Seconds since the epoch, or 0 on a clock before it — the marker is a
/// human-readable "how long has this been going", not an ordering key.
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
