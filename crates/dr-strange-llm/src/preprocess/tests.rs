//! The **router's** tests: dispatch, merge, ignore rules, provenance, the
//! capability boundary. The Rust parser's own tests moved with it to the
//! extensions repository — what stays here is everything the host owns, probed
//! with a handler small enough to be obviously correct.

use super::*;

/// A scratch tree that cleans up after itself.
struct Tree(std::path::PathBuf);

impl Tree {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("drsg-router-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn write(&self, rel: &str, body: &str) -> &Self {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        self
    }

    fn host(&self) -> LocalFiles {
        LocalFiles::new(&self.0).unwrap()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A handler small enough to be obviously correct: claims `.rs`, emits one
/// node per input named by its path, and one edge so edge-stamping has
/// something to stamp. What it does is beside the point — it exists so the
/// *router's* behaviour is what a failure implicates.
struct Probe;

impl Preprocessor for Probe {
    fn manifest(&self) -> Manifest {
        Manifest {
            name: "probe".into(),
            version: "1".into(),
            extensions: vec!["rs".into()],
            logo: None,
            build: None,
            source: None,
        }
    }

    fn preprocess(&self, input: &Input<'_>, _host: &dyn Host) -> Result<Preprocessed> {
        let mut out = Preprocessed::default();
        let names: Vec<String> = match input {
            Input::Document { name, .. } => vec![(*name).to_string()],
            Input::Files { paths } => paths.to_vec(),
        };
        for name in &names {
            out.nodes.push(DigestNode {
                key: format!("probe::{name}"),
                label: "Probed".into(),
                extra_labels: Vec::new(),
                props: Default::default(),
            });
        }
        if let Some(first) = names.first() {
            out.edges.push(DigestEdge {
                src: format!("probe::{first}"),
                dst: format!("probe::{first}"),
                ty: "SELF".into(),
                props: Default::default(),
            });
        }
        Ok(out)
    }
}

fn probe() -> Plugins {
    Plugins::from_handlers(vec![Box::new(Probe)])
}

/// Resolution is declared, never guessed: an explicit name wins, then a
/// declared extension, then the built-in document reader.
#[test]
fn routing_order_is_override_then_extension_then_builtin() {
    let t = Tree::new("routing");
    t.write("src/lib.rs", "pub fn a() {}");
    let host = t.host();
    let plugins = probe();

    // Extension picks the probe.
    let by_ext = route_document("thing.rs", b"pub fn a() {}", None, &host, &plugins).unwrap();
    assert_eq!(by_ext.nodes.len(), 1);
    assert_eq!(by_ext.nodes[0].label, "Probed");

    // No declared extension falls back to the document reader: prose, no facts.
    let fallback = route_document("notes.md", b"# Hi", None, &host, &plugins).unwrap();
    assert!(fallback.nodes.is_empty());
    assert!(fallback.prose.contains("Hi"));

    // An explicit handler wins over the extension.
    let forced = route_document("notes.md", b"anything", Some("probe"), &host, &plugins).unwrap();
    assert_eq!(forced.nodes.len(), 1);

    // And an unknown one is an error naming what exists, not a silent fallback.
    let err = match route_document("x.md", b"", Some("cobol"), &host, &plugins) {
        Ok(_) => panic!("an unknown handler must not fall through"),
        Err(e) => e,
    };
    assert!(err.to_string().contains("probe"), "{err}");
}

/// A repository is code *and* markdown *and* a binary nobody can read.
#[test]
fn a_polyglot_tree_fans_out_and_merges() {
    let t = Tree::new("poly");
    t.write("src/lib.rs", "pub fn only() {}")
        .write("README.md", "# Title\n\nSome prose.")
        .write("notes.txt", "loose notes");
    std::fs::write(t.0.join("logo.bin"), [0xff, 0xfe, 0x00, 0x01]).unwrap();

    let out = route_tree(&t.host(), None, &probe()).unwrap();

    assert!(
        out.nodes.iter().any(|n| n.key == "probe::src/lib.rs"),
        "the handler's facts are missing"
    );
    assert!(out.prose.contains("Some prose"), "markdown prose missing");
    assert!(out.prose.contains("loose notes"), "text prose missing");
    // Each file's prose is announced, so no chunk straddles two of them.
    assert!(
        out.prose.matches(SOURCE_MARKER).count() >= 2,
        "{}",
        out.prose
    );
    assert!(out.report.skipped >= 1, "the binary should be counted");
    assert!(
        out.report.handlers.iter().any(|(n, _)| n == "probe@1"),
        "the report should name the handlers that ran: {:?}",
        out.report.handlers
    );
}

/// Everything a handler emits is marked by the router, so a later reader can
/// always separate a parsed fact from a model's guess — even when the handler
/// itself forgot.
#[test]
fn facts_carry_their_provenance() {
    let t = Tree::new("provenance");
    t.write("src/lib.rs", "pub fn a() {}");
    let out = route_tree(&t.host(), None, &probe()).unwrap();

    let stamped = |props: &dr_strange_core::Properties| {
        matches!(
            props.get("_generated_by").map(|d| &d.value),
            Some(dr_strange_core::PropValue::Str(s)) if s == "probe@1"
        )
    };
    assert!(out.nodes.iter().all(|n| stamped(&n.props)));
    assert!(out.edges.iter().all(|e| stamped(&e.props)));
}

/// Facts with no prose means the model is never called at all — the headline
/// of §11, and the property the caller keys its skip on.
#[test]
fn a_code_only_tree_needs_no_model() {
    let t = Tree::new("nomodel");
    t.write("src/lib.rs", "pub fn a() {}");
    let out = route_tree(&t.host(), None, &probe()).unwrap();

    assert!(!out.nodes.is_empty());
    assert!(!out.needs_model(), "no prose means no model call");
}

/// A manifest or a CI workflow is not a format the document reader converts,
/// but it is readable text that says real things about a project — so an
/// unclaimed text file becomes fenced prose rather than being dropped.
#[test]
fn config_files_become_fenced_prose_rather_than_being_dropped() {
    let t = Tree::new("configs");
    t.write("Cargo.toml", "[package]\nname = \"k\"\n")
        .write("deploy.yaml", "replicas: 3\n")
        .write("src/lib.rs", "pub fn a() {}");

    let out = route_tree(&t.host(), None, &probe()).unwrap();
    assert!(out.prose.contains("```toml"), "{}", out.prose);
    assert!(out.prose.contains("replicas: 3"), "{}", out.prose);
    // The code in the same tree is still facts, not prose.
    assert!(out.nodes.iter().any(|n| n.label == "Probed"));
    assert!(!out.prose.contains("pub fn a"));
}

/// When a whole class of source has no handler, the report says so by name —
/// a tree of `.rs` with no parser installed must not silently become prose.
#[test]
fn an_unclaimed_source_class_is_named_in_the_report() {
    let t = Tree::new("unclaimed");
    t.write("a.zig", "const x = 1;\n")
        .write("b.zig", "const y = 2;\n");

    // No handlers at all — the post-move default until something is installed.
    let out = route_tree(&t.host(), None, &Plugins::builtin()).unwrap();
    assert!(
        out.report
            .notes
            .iter()
            .any(|n| n.contains(".zig (2)") && n.contains("plugin")),
        "{:?}",
        out.report.notes
    );
}

/// A scanned PDF is a document the reader recognised and found no text in.
/// anydoc 0.2 refuses the whole conversion for one, and a PDF's bytes are not
/// UTF-8, so the plain-text fallback drops it with no line at all — a digest
/// that quietly loses a file the caller can see in the directory.
#[test]
fn a_scanned_pdf_is_named_in_the_report_rather_than_dropped() {
    let t = Tree::new("scanned-pdf");
    t.write("README.md", "# hi");
    std::fs::write(t.0.join("scan.pdf"), crate::document::tests::scanned_pdf()).unwrap();

    let out = route_tree(&t.host(), None, &Plugins::builtin()).unwrap();
    assert!(
        out.report
            .notes
            .iter()
            .any(|n| n.contains("scan.pdf") && n.contains("needs OCR")),
        "the scan left no trace in the report: {:?}",
        out.report.notes
    );
    // And the readable file beside it is unaffected.
    assert!(out.prose.contains("# hi"), "{}", out.prose);
}

/// Two handlers claiming one key is a plugin bug, kept visible: the first
/// wins, the collision is named, and the ingest is not failed over it.
#[test]
fn a_cross_handler_collision_is_counted_not_fatal() {
    struct Same(&'static str);
    impl Preprocessor for Same {
        fn manifest(&self) -> Manifest {
            Manifest {
                name: self.0.into(),
                version: "1".into(),
                extensions: vec![match self.0 {
                    "one" => "aa".into(),
                    _ => "bb".into(),
                }],
                logo: None,
                build: None,
                source: None,
            }
        }
        fn preprocess(&self, _: &Input<'_>, _: &dyn Host) -> Result<Preprocessed> {
            let mut out = Preprocessed::default();
            out.nodes.push(DigestNode {
                key: "shared".into(),
                label: self.0.to_uppercase(),
                extra_labels: Vec::new(),
                props: Default::default(),
            });
            Ok(out)
        }
    }

    let t = Tree::new("collision");
    t.write("x.aa", "").write("y.bb", "");
    let plugins = Plugins::from_handlers(vec![Box::new(Same("one")), Box::new(Same("two"))]);
    let out = route_tree(&t.host(), None, &plugins).unwrap();

    assert_eq!(out.nodes.iter().filter(|n| n.key == "shared").count(), 1);
    assert_eq!(
        out.nodes[0].label, "ONE",
        "the first handler's node is kept"
    );
    assert!(
        out.report.collisions.iter().any(|c| c.contains("shared")),
        "{:?}",
        out.report.collisions
    );
}

/// A project's own ignore file is the best statement of what is derived — and
/// it has to be possible to disagree with it. This is the walker's behaviour,
/// so it is asserted on the walker.
#[test]
fn gitignore_is_honoured_and_can_be_turned_off() {
    let t = Tree::new("ignore");
    t.write(".gitignore", "generated.rs\n")
        .write("src/lib.rs", "pub fn kept() {}")
        .write("src/generated.rs", "pub fn generated() {}");

    let honoured = t.host().list("").unwrap();
    assert!(
        !honoured.iter().any(|p| p.contains("generated.rs")),
        "{honoured:?}"
    );

    let off = LocalFiles::with_policy(
        &t.0,
        IgnorePolicy {
            gitignore: false,
            ..Default::default()
        },
    )
    .unwrap();
    let listed = off.list("").unwrap();
    assert!(
        listed.iter().any(|p| p.contains("generated.rs")),
        "{listed:?}"
    );
}

/// `target/` is skipped even with no ignore file at all, because a build
/// directory can outweigh the source it came from by orders of magnitude.
#[test]
fn build_directories_are_skipped_without_any_ignore_file() {
    let t = Tree::new("builtin-dirs");
    t.write("src/lib.rs", "pub fn kept() {}")
        .write("target/debug/thing.rs", "pub fn derived() {}");

    let listed = t.host().list("").unwrap();
    assert!(!listed.iter().any(|p| p.contains("target/")), "{listed:?}");
}

/// What the host will answer *is* the capability grant, so it must not answer
/// for anything outside the directory it was given.
#[test]
fn the_host_refuses_to_read_outside_its_root() {
    let t = Tree::new("escape");
    t.write("src/lib.rs", "pub fn a() {}");
    let host = t.host();

    assert!(host.read("src/lib.rs").is_ok());
    let err = host
        .read("../../../etc/passwd")
        .expect_err("a path outside the root must be refused");
    let msg = err.to_string();
    assert!(
        msg.contains("outside") || msg.contains("resolving"),
        "{msg}"
    );
}

/// `read` and `list` answer the same question. A plugin used to be able to
/// read what the listing withheld — `.env` above all — because `read` checked
/// only the root and `list` alone applied the ignore policy; the listing was
/// a suggestion. Now a path the policy hides is refused however it is spelt,
/// and only a host that hides nothing (the history reader's, over `.git`)
/// answers for a dotfile.
#[test]
fn the_host_will_not_read_what_it_would_not_list() {
    let t = Tree::new("read-policy");
    t.write(".env", "API_KEY=sk-secret")
        .write(".gitignore", "credentials.json\n")
        .write("credentials.json", "{\"token\":\"t\"}")
        .write("target/debug/out.txt", "derived")
        .write("src/lib.rs", "pub fn a() {}");
    let host = t.host();

    // A hostile plugin does not call `list` first; `read` must still know.
    for hidden in [".env", "credentials.json", "target/debug/out.txt"] {
        assert!(host.read(hidden).is_err(), "{hidden} must be refused");
    }
    let msg = host
        .read(".env")
        .expect_err(".env must be refused")
        .to_string();
    assert!(msg.contains("ignore policy"), "{msg}");
    // Spelling does not get around it: the check is on the resolved path.
    assert!(host.read("./src/../.env").is_err());
    assert!(host.read("src/./../credentials.json").is_err());
    // What the listing names is readable, and so spelt oddly.
    assert_eq!(host.read("src/lib.rs").unwrap(), b"pub fn a() {}");
    assert!(host.read("./src/../src/lib.rs").is_ok());
    assert!(!host.list("").unwrap().iter().any(|p| p.contains(".env")));

    // A host that hides nothing reads everything under its root — the
    // history reader depends on it — and still only regular files.
    let open = LocalFiles::with_policy(
        &t.0,
        IgnorePolicy {
            gitignore: false,
            dockerignore: false,
            hidden: false,
            builtin_dirs: false,
            extra: Vec::new(),
            tracked_only: false,
        },
    )
    .unwrap();
    assert_eq!(open.read(".env").unwrap(), b"API_KEY=sk-secret");
    assert!(open.read("src").is_err(), "a directory is not a file");
}

// ---- sync (watch mode) ----------------------------------------------------

use dr_strange_core::Properties;

/// A code-shaped handler for the sync tests: claims `.aa`; each line of a
/// file is a symbol, `name->key` also asserts a CALLS edge onto `key`. Small
/// enough that what a failure implicates is the sync, not the parser.
struct AaLang;

impl AaLang {
    fn file_prop(path: &str) -> Properties {
        let mut p = Properties::new();
        p.insert(
            "file".into(),
            PropDesc::described("file", PropValue::Str(path.to_string())),
        );
        p
    }
}

impl Preprocessor for AaLang {
    fn manifest(&self) -> Manifest {
        Manifest {
            name: "aa".into(),
            version: "1".into(),
            extensions: vec!["aa".into()],
            logo: None,
            build: None,
            source: None,
        }
    }

    fn preprocess(&self, input: &Input<'_>, host: &dyn Host) -> Result<Preprocessed> {
        let mut out = Preprocessed::default();
        let Input::Files { paths } = input else {
            anyhow::bail!("sync routes files");
        };
        // A package-style umbrella node no file owns — its key is not a path
        // and it carries no `file` prop, so a sync never attributes it to a
        // commit. Its CONTAINS edges are re-asserted by every parse, which is
        // exactly the duplicate-edge trap the sync must not fall into.
        out.nodes.push(DigestNode {
            key: "pkg".into(),
            label: "Package".into(),
            extra_labels: Vec::new(),
            props: Properties::new(),
        });
        for path in *paths {
            out.nodes.push(DigestNode {
                key: path.clone(),
                label: "File".into(),
                extra_labels: Vec::new(),
                props: Properties::new(),
            });
            // A module-style node: keyed by a logical name, its file carried
            // under `path` (rust's convention for file-level modules) — the
            // sync must attribute it to the file all the same.
            let mut mprops = Properties::new();
            mprops.insert(
                "path".into(),
                PropDesc::described("file", PropValue::Str(path.clone())),
            );
            out.nodes.push(DigestNode {
                key: format!("mod::{path}"),
                label: "Module".into(),
                extra_labels: Vec::new(),
                props: mprops,
            });
            out.edges.push(DigestEdge {
                src: "pkg".into(),
                dst: path.clone(),
                ty: "CONTAINS".into(),
                props: Properties::new(),
            });
            let body = String::from_utf8(host.read(path)?)?;
            for line in body.lines().filter(|l| !l.trim().is_empty()) {
                let (name, callee) = match line.split_once("->") {
                    Some((n, c)) => (n.trim(), Some(c.trim())),
                    None => (line.trim(), None),
                };
                let (name, label) = name.split_once(':').unwrap_or((name, "Function"));
                let key = format!("{path}::{name}");
                out.nodes.push(DigestNode {
                    key: key.clone(),
                    label: label.into(),
                    extra_labels: Vec::new(),
                    props: Self::file_prop(path),
                });
                out.edges.push(DigestEdge {
                    src: path.clone(),
                    dst: key.clone(),
                    ty: "CONTAINS".into(),
                    props: Properties::new(),
                });
                if let Some(callee) = callee {
                    out.edges.push(DigestEdge {
                        src: key,
                        dst: callee.to_string(),
                        ty: "CALLS".into(),
                        props: Properties::new(),
                    });
                }
            }
        }
        Ok(out)
    }
}

fn sync_fixture(name: &str) -> (Tree, dr_strange_core::Database, Plugins) {
    let tree = Tree::new(name);
    tree.write("a.aa", "f->b.aa::h\ng\n");
    tree.write("b.aa", "h->a.aa::f\n");
    let db = dr_strange_core::Database::in_memory().unwrap();
    db.create_plane("code", Properties::new()).unwrap();
    let plugins = Plugins::from_handlers(vec![Box::new(AaLang)]);
    let delta = CommitDelta {
        changed: vec!["a.aa".to_string(), "b.aa".to_string()],
        ..Default::default()
    };
    sync_paths(&db, "code", &tree.host(), &delta, &plugins, "test", "c0").unwrap();
    (tree, db, plugins)
}

fn key_id(db: &dr_strange_core::Database, key: &str) -> Option<dr_strange_core::NodeId> {
    db.plane("code")
        .unwrap()
        .node_by_key(key)
        .unwrap()
        .map(|n| n.id)
}

fn calls(db: &dr_strange_core::Database, src: &str) -> Vec<String> {
    let plane = db.plane("code").unwrap();
    let Some(id) = key_id(db, src) else {
        return Vec::new();
    };
    let mut out: Vec<String> = plane
        .neighbors(id, dr_strange_core::Dir::Out, Some("CALLS"))
        .unwrap()
        .into_iter()
        .filter_map(|n| plane.node(n.node).unwrap().and_then(|r| r.external_key))
        .collect();
    out.sort();
    out
}

/// A commit's tree read back through git yields the keys the checkout does,
/// so a symbol located at an old commit carries today's key.
#[test]
fn a_tree_read_at_a_commit_yields_the_keys_the_checkout_does() {
    let repo = crate::git::scratch::Repo::new("parity");
    let sha = repo
        .write("a.aa", "f->b.aa::h\ng\n")
        .write("b.aa", "h->a.aa::f\n")
        .commit("one");
    let plugins = Plugins::from_handlers(vec![Box::new(AaLang)]);
    let keys = |host: &dyn Host| -> Vec<String> {
        let out = route_tree(host, None, &plugins).unwrap();
        out.nodes.into_iter().map(|n| n.key).collect()
    };
    let local = LocalFiles::new(&repo.0).unwrap();
    let at = || {
        crate::git::GitTree::open(&repo.0, sha.clone())
            .unwrap()
            .with_label(local.label())
    };
    let then = keys(&at());
    assert_eq!(then, keys(&local));
    repo.write("a.aa", "renamed\n");
    assert_ne!(keys(&local), then, "the checkout moved on");
    assert_eq!(keys(&at()), then, "the commit did not");
}

#[test]
fn the_first_sync_loads_the_whole_set() {
    let (_tree, db, _plugins) = sync_fixture("first");
    // 2 files + 3 functions, and the cross-file calls resolved both ways.
    for key in ["a.aa", "b.aa", "a.aa::f", "a.aa::g", "b.aa::h"] {
        assert!(key_id(&db, key).is_some(), "missing {key}");
    }
    assert_eq!(calls(&db, "a.aa::f"), vec!["b.aa::h"]);
    assert_eq!(calls(&db, "b.aa::h"), vec!["a.aa::f"]);
}

#[test]
fn a_modified_file_drops_its_stale_symbols_and_keeps_incoming_edges() {
    let (tree, db, plugins) = sync_fixture("modify");
    // g disappears; f survives the rewrite.
    tree.write("a.aa", "f->b.aa::h\n");
    let delta = CommitDelta {
        changed: vec!["a.aa".to_string()],
        ..Default::default()
    };
    let stats = sync_paths(&db, "code", &tree.host(), &delta, &plugins, "test", "c1").unwrap();
    assert!(key_id(&db, "a.aa::g").is_none(), "stale symbol survived");
    assert!(key_id(&db, "a.aa::f").is_some());
    // The untouched file's assertion onto the surviving node stands — under
    // diff-apply the node was never deleted, so nothing needed re-attaching.
    assert_eq!(calls(&db, "b.aa::h"), vec!["a.aa::f"]);
    assert_eq!(stats.edges_reattached, 0);
    assert_eq!(stats.nodes_deleted, 1, "exactly g goes");
    // …and the re-parsed file's own outgoing edge still resolves cross-file.
    assert_eq!(calls(&db, "a.aa::f"), vec!["b.aa::h"]);
}

/// A changed label set re-creates the node, which cascades its edges away:
/// every edge the tree still asserts onto it must come back with it.
#[test]
fn a_relabelled_symbol_keeps_the_edges_the_tree_still_asserts() {
    let (tree, db, plugins) = sync_fixture("relabel");
    tree.write("a.aa", "f:Method->b.aa::h\ng\n");
    let delta = CommitDelta {
        changed: vec!["a.aa".to_string()],
        ..Default::default()
    };
    sync_paths(&db, "code", &tree.host(), &delta, &plugins, "test", "c1").unwrap();
    let plane = db.plane("code").unwrap();
    let f = plane.node_by_key("a.aa::f").unwrap().unwrap();
    assert_eq!(f.labels, vec!["Method".to_string()]);
    assert_eq!(calls(&db, "a.aa::f"), vec!["b.aa::h"], "its own call");
    assert_eq!(calls(&db, "b.aa::h"), vec!["a.aa::f"], "the call onto it");
    let contains = plane
        .neighbors(f.id, dr_strange_core::Dir::In, Some("CONTAINS"))
        .unwrap();
    assert_eq!(contains.len(), 1, "its file's CONTAINS");
}

#[test]
fn a_deleted_file_takes_its_nodes_and_dangling_calls_with_it() {
    let (tree, db, plugins) = sync_fixture("delete");
    std::fs::remove_file(tree.0.join("b.aa")).unwrap();
    let delta = CommitDelta {
        deleted: vec!["b.aa".to_string()],
        ..Default::default()
    };
    let stats = sync_paths(&db, "code", &tree.host(), &delta, &plugins, "test", "c1").unwrap();
    assert_eq!(
        stats.nodes_deleted, 3,
        "File node, its module node, and its one function"
    );
    assert!(key_id(&db, "b.aa").is_none());
    assert!(key_id(&db, "b.aa::h").is_none());
    // f's call onto the deleted symbol cascaded away with its target.
    assert_eq!(calls(&db, "a.aa::f"), Vec::<String>::new());
}

/// A node keyed by a logical name whose file lives under `path` (rust's
/// file-level module) must be attributed — and so deleted — with its file.
#[test]
fn path_prop_attributes_a_node_to_its_file() {
    let (tree, db, plugins) = sync_fixture("pathprop");
    assert!(key_id(&db, "mod::b.aa").is_some(), "module node missing");
    std::fs::remove_file(tree.0.join("b.aa")).unwrap();
    let delta = CommitDelta {
        deleted: vec!["b.aa".to_string()],
        ..Default::default()
    };
    sync_paths(&db, "code", &tree.host(), &delta, &plugins, "test", "c1").unwrap();
    assert!(
        key_id(&db, "mod::b.aa").is_none(),
        "a path-attributed node outlived its file"
    );
}

/// The trap the first live drill caught: a fact edge whose source the fold
/// did not re-create (the package umbrella, or any node without file
/// attribution) still has its old copy standing, and every fold re-asserts
/// it. One copy must survive, however many folds run.
#[test]
fn edges_from_untouched_sources_never_duplicate() {
    let (tree, db, plugins) = sync_fixture("dedup");
    for run in ["c1", "c2", "c3"] {
        tree.write(
            "a.aa",
            &format!(
                "f->b.aa::h
// {run}
"
            ),
        );
        let delta = CommitDelta {
            changed: vec!["a.aa".to_string()],
            ..Default::default()
        };
        sync_paths(&db, "code", &tree.host(), &delta, &plugins, "test", run).unwrap();
    }
    let plane = db.plane("code").unwrap();
    let pkg = plane.node_by_key("pkg").unwrap().unwrap();
    let onto_a: Vec<_> = plane
        .neighbors(pkg.id, dr_strange_core::Dir::Out, Some("CONTAINS"))
        .unwrap()
        .into_iter()
        .filter(|n| plane.node(n.node).unwrap().and_then(|r| r.external_key) == Some("a.aa".into()))
        .collect();
    assert_eq!(onto_a.len(), 1, "one CONTAINS per fold would stack forever");
}

#[test]
fn reserved_and_vector_props_survive_the_reload() {
    let (tree, db, plugins) = sync_fixture("carry");
    {
        let plane = db.plane("code").unwrap();
        let id = key_id(&db, "a.aa::f").unwrap();
        let mut txn = plane.write().unwrap();
        txn.set_prop(
            id,
            "emb",
            PropDesc::described("embedding", PropValue::Vector(vec![1.0, 0.0])),
        )
        .unwrap();
        txn.set_prop(
            id,
            "_reviewed",
            PropDesc::described("mark", PropValue::Bool(true)),
        )
        .unwrap();
        txn.commit().unwrap();
    }
    tree.write("a.aa", "f->b.aa::h\n");
    let delta = CommitDelta {
        changed: vec!["a.aa".to_string()],
        ..Default::default()
    };
    let before = db.commit_seq().unwrap();
    sync_paths(&db, "code", &tree.host(), &delta, &plugins, "test", "c1").unwrap();
    // The reload and the carry-over are one commit: a reader never sees the
    // re-created node without its vector, and a crash cannot strand it so.
    assert_eq!(db.commit_seq().unwrap(), before + 1, "one transaction");
    let node = db
        .plane("code")
        .unwrap()
        .node_by_key("a.aa::f")
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            node.properties.get("emb").map(|d| &d.value),
            Some(PropValue::Vector(_))
        ),
        "embedding lost in the reload"
    );
    assert!(node.properties.contains_key("_reviewed"));
    // `_run` names the fold that last *changed* this node's content — f's
    // facts did not change here, so its provenance stays at the first sync
    // rather than churning on every fold that merely re-read the file.
    assert!(
        matches!(node.properties.get("_run").map(|d| &d.value), Some(PropValue::Str(s)) if s == "c0")
    );
}

/// `--force` against a plane that does not exist yet is simply the initial
/// build: nothing to drop, everything to load, baseline established.
#[test]
fn resync_builds_a_plane_that_never_existed() {
    let tree = Tree::new("resync-fresh");
    tree.write(
        "a.aa", "f
",
    );
    let db = dr_strange_core::Database::in_memory().unwrap();
    let plugins = Plugins::from_handlers(vec![Box::new(AaLang)]);
    assert!(db.plane("code").is_err(), "plane must not pre-exist");
    let stats = resync(&db, "code", &tree.host(), &plugins, "test", "r1").unwrap();
    assert!(key_id(&db, "a.aa::f").is_some());
    assert_eq!(stats.nodes_deleted, 0, "nothing existed to delete");
}

/// `--force`: the plane is rebuilt from the whole tree — junk from a
/// mismatched past is gone, and running it twice is idempotent.
#[test]
fn resync_replaces_the_plane_wholesale() {
    let (tree, db, plugins) = sync_fixture("resync");
    // Pollute the plane the way a basis mismatch would: an unattributable
    // node the incremental sync could never clean up.
    {
        let plane = db.plane("code").unwrap();
        let mut txn = plane.write().unwrap();
        txn.create_node_with_key("junk::orphan", &["Junk"], Properties::new())
            .unwrap();
        txn.commit().unwrap();
    }
    let first = resync(&db, "code", &tree.host(), &plugins, "test", "r1").unwrap();
    assert!(
        key_id(&db, "junk::orphan").is_none(),
        "junk survived --force"
    );
    assert!(key_id(&db, "a.aa::f").is_some());
    assert_eq!(
        calls(&db, "b.aa::h"),
        vec!["a.aa::f"],
        "cross-file resolution"
    );

    let second = resync(&db, "code", &tree.host(), &plugins, "test", "r2").unwrap();
    assert_eq!(first.nodes_loaded, second.nodes_loaded, "not idempotent");
    assert_eq!(first.edges_written, second.edges_written, "not idempotent");
}

/// A host that looks at the plane from *inside* the rebuild. `read` runs while
/// the refill is in flight, which is the only moment the marker is meant to be
/// visible — and the only moment a real caller could be misled.
struct Peeking<'a> {
    inner: LocalFiles,
    db: &'a dr_strange_core::Database,
    saw_marker: std::sync::atomic::AtomicBool,
    saw_previous: std::sync::atomic::AtomicBool,
}

impl Host for Peeking<'_> {
    fn list(&self, suffix: &str) -> Result<Vec<String>> {
        self.inner.list(suffix)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        use std::sync::atomic::Ordering::Relaxed;
        if let Ok(plane) = self.db.plane("code") {
            if let Ok(props) = plane.properties()
                && props.contains_key(dr_strange_core::compact::REBUILDING_PROP)
            {
                self.saw_marker.store(true, Relaxed);
            }
            if matches!(plane.node_by_key("a.aa::f"), Ok(Some(_))) {
                self.saw_previous.store(true, Relaxed);
            }
        }
        self.inner.read(path)
    }
}

/// `--force` reads the tree first and only then drops the plane, so while the
/// parsers run the previous graph is still the one a reader sees — not an empty
/// plane, and so nothing to be misled by. The marker covers what is left: the
/// refill itself, after the old plane is gone and before the new facts land.
/// It comes off the moment the rebuild finishes.
#[test]
fn a_rebuild_reads_the_tree_before_it_drops_what_it_will_replace() {
    use std::sync::atomic::Ordering::Relaxed;
    let tree = Tree::new("resync-marker");
    tree.write("a.aa", "f\n").write("b.aa", "g\n");
    let db = dr_strange_core::Database::in_memory().unwrap();
    let plugins = Plugins::from_handlers(vec![Box::new(AaLang)]);

    // A plane to protect: the rebuild below must not drop it to read the tree.
    resync(&db, "code", &tree.host(), &plugins, "test", "r0").unwrap();
    assert!(
        key_id(&db, "a.aa::f").is_some(),
        "the fixture built a plane"
    );

    let host = Peeking {
        inner: tree.host(),
        db: &db,
        saw_marker: std::sync::atomic::AtomicBool::new(false),
        saw_previous: std::sync::atomic::AtomicBool::new(false),
    };
    resync(&db, "code", &host, &plugins, "test", "r1").unwrap();

    assert!(
        host.saw_previous.load(Relaxed),
        "the tree was read against a dropped plane — a parser that fails here \
         would leave nothing behind"
    );
    assert!(
        !host.saw_marker.load(Relaxed),
        "the plane was marked as rebuilding before a rebuild could even fail"
    );
    let props = db.plane("code").unwrap().properties().unwrap();
    assert!(
        !props.contains_key(dr_strange_core::compact::REBUILDING_PROP),
        "a finished rebuild must stop claiming to be one"
    );
}

/// A rebuild replaces a plane's facts, not the plane. An attachment is
/// recorded on the plane itself, so dropping the property map detached every
/// graph this one could reach — and `drsg init --rebuild`, whose whole job is
/// to re-read the tree, did exactly that.
#[test]
fn a_rebuild_keeps_what_the_plane_itself_records() {
    let tree = Tree::new("resync-props");
    tree.write("a.aa", "f\n");
    let db = dr_strange_core::Database::in_memory().unwrap();
    let plugins = Plugins::from_handlers(vec![Box::new(AaLang)]);

    resync(&db, "code", &tree.host(), &plugins, "test", "r0").unwrap();
    // A second plane to attach, and a property of the operator's own.
    db.create_plane("notes", dr_strange_core::Properties::new())
        .unwrap();
    dr_strange_core::attach::record(
        &db,
        "code",
        dr_strange_core::attach::Attachment::new("notes", None, None),
    )
    .unwrap();
    let plane = db.plane("code").unwrap();
    let mut props = plane.properties().unwrap();
    props.insert(
        "owner".into(),
        dr_strange_core::PropDesc::new(dr_strange_core::PropValue::Str("platform".into())),
    );
    plane.set_properties(props).unwrap();

    tree.write("b.aa", "g\n");
    resync(&db, "code", &tree.host(), &plugins, "test", "r1").unwrap();

    assert!(
        key_id(&db, "b.aa::g").is_some(),
        "the rebuild did re-read the tree"
    );
    let attached = dr_strange_core::attach::Attachments::of(&db.plane("code").unwrap()).unwrap();
    assert_eq!(
        attached
            .list()
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["notes"],
        "the attachment must survive a rebuild of the plane's facts"
    );
    let props = db.plane("code").unwrap().properties().unwrap();
    assert!(
        props.contains_key("owner"),
        "so must an operator's own property"
    );
    assert!(
        !props.contains_key(dr_strange_core::compact::REBUILDING_PROP),
        "and the marker still comes off"
    );
}

// ---- P0 eval harness: fold-vs-full convergence -----------------------------

/// A handler that resolves cross-file the way the real parsers do: a call
/// edge is emitted only when its target is defined by a file **in the same
/// assemble batch**. Whole-tree digests see everything; per-file folds see
/// one file — which is exactly the divergence the benchmark exposed
/// (catalog::count misbound in a fold, correct in a full digest).
struct XLang;

impl Preprocessor for XLang {
    fn manifest(&self) -> Manifest {
        Manifest {
            name: "xx".into(),
            version: "1".into(),
            extensions: vec!["xx".into()],
            logo: None,
            build: None,
            source: None,
        }
    }

    fn preprocess(&self, input: &Input<'_>, host: &dyn Host) -> Result<Preprocessed> {
        let mut out = Preprocessed::default();
        let Input::Files { paths } = input else {
            anyhow::bail!("files only");
        };
        // Batch-wide definition table — the "assemble sees the batch" model.
        let mut defined: Vec<(String, String)> = Vec::new(); // (name, key)
        let mut bodies: Vec<(String, String)> = Vec::new();
        for path in *paths {
            let body = String::from_utf8(host.read(path)?)?;
            for line in body.lines().filter(|l| !l.trim().is_empty()) {
                let name = line.split("->").next().unwrap().trim().to_string();
                defined.push((name.clone(), format!("{path}::{name}")));
            }
            bodies.push((path.clone(), body));
        }
        for (path, body) in &bodies {
            for line in body.lines().filter(|l| !l.trim().is_empty()) {
                let (name, callee) = match line.split_once("->") {
                    Some((n, c)) => (n.trim(), Some(c.trim())),
                    None => (line.trim(), None),
                };
                let key = format!("{path}::{name}");
                out.nodes.push(DigestNode {
                    key: key.clone(),
                    label: "Function".into(),
                    extra_labels: Vec::new(),
                    props: {
                        let mut p = Properties::new();
                        p.insert(
                            "file".into(),
                            PropDesc::described("file", PropValue::Str(path.clone())),
                        );
                        p
                    },
                });
                if let Some(callee) = callee {
                    // Resolve against the batch, like a real assemble.
                    if let Some((_, dst)) = defined.iter().find(|(n, _)| n == callee) {
                        out.edges.push(DigestEdge {
                            src: key,
                            dst: dst.clone(),
                            ty: "CALLS".into(),
                            props: Properties::new(),
                        });
                    } else {
                        out.report.notes.push(format!("unresolved: {callee}"));
                    }
                }
            }
        }
        Ok(out)
    }
}

/// One plane's shape as comparable sets: node keys and (src, ty, dst) edges.
fn graph_shape(
    db: &dr_strange_core::Database,
    plane: &str,
) -> (
    std::collections::BTreeSet<String>,
    std::collections::BTreeSet<(String, String, String)>,
) {
    let p = db.plane(plane).unwrap();
    let mut keys = std::collections::BTreeSet::new();
    let mut edges = std::collections::BTreeSet::new();
    for n in p.query().scan_all().nodes().unwrap() {
        let Some(k) = n.external_key.clone() else {
            continue;
        };
        for hop in p.neighbors(n.id, dr_strange_core::Dir::Out, None).unwrap() {
            let dst = p
                .node(hop.node)
                .unwrap()
                .and_then(|r| r.external_key)
                .unwrap_or_default();
            let ty = p.edge(hop.edge).unwrap().unwrap().ty;
            edges.insert((k.clone(), ty, dst));
        }
        keys.insert(k);
    }
    (keys, edges)
}

/// A handler whose stamp is one of the ops readers. What it parses is beside
/// the point: the split is made on `_generated_by`, so a handler named
/// `compose` is exactly what exercises it.
struct OpsLang;

impl Preprocessor for OpsLang {
    fn manifest(&self) -> Manifest {
        Manifest {
            name: "compose".into(),
            version: "1".into(),
            extensions: vec!["compose".into()],
            logo: None,
            build: None,
            source: None,
        }
    }

    fn preprocess(&self, input: &Input<'_>, _host: &dyn Host) -> Result<Preprocessed> {
        let mut out = Preprocessed::default();
        let names: Vec<String> = match input {
            Input::Document { name, .. } => vec![(*name).to_string()],
            Input::Files { paths } => paths.to_vec(),
        };
        for name in &names {
            out.nodes.push(DigestNode {
                key: format!("svc:{name}"),
                label: "Workload".into(),
                extra_labels: Vec::new(),
                props: Default::default(),
            });
        }
        Ok(out)
    }
}

fn ops_fixture(name: &str, manifest: bool) -> (Tree, dr_strange_core::Database, Plugins) {
    let tree = Tree::new(name);
    tree.write("a.aa", "f->b.aa::h\ng\n");
    tree.write("b.aa", "h->a.aa::f\n");
    if manifest {
        tree.write("stack.compose", "api\n");
    }
    let db = dr_strange_core::Database::in_memory().unwrap();
    db.create_plane("code", Properties::new()).unwrap();
    let plugins = Plugins::from_handlers(vec![Box::new(AaLang), Box::new(OpsLang)]);
    (tree, db, plugins)
}

fn fold(db: &dr_strange_core::Database, tree: &Tree, plugins: &Plugins, run: &str) -> SyncStats {
    sync_paths(
        db,
        "code",
        &tree.host(),
        &CommitDelta::default(),
        plugins,
        "test",
        run,
    )
    .unwrap()
}

/// An ops reader's facts belong beside the code, not in it (arch/10-ops.md
/// §2): a workload and a function answer different questions, and a chart
/// changes on a different cadence from the code it deploys.
#[test]
fn an_ops_readers_facts_land_in_the_plane_beside_the_code() {
    let (tree, db, plugins) = ops_fixture("ops-split", true);
    let stats = fold(&db, &tree, &plugins, "c0");

    let code = db.plane("code").unwrap();
    let ops = db.plane("code_ops").unwrap();
    assert!(
        code.node_by_key("svc:stack.compose").unwrap().is_none(),
        "the workload is in the code plane"
    );
    assert!(
        ops.node_by_key("svc:stack.compose").unwrap().is_some(),
        "the workload is not in the ops plane"
    );
    // The code is still where it was.
    assert!(code.node_by_key("a.aa::f").unwrap().is_some());
    assert!(ops.node_by_key("a.aa::f").unwrap().is_none());
    assert!(
        stats.notes.iter().any(|n| n.contains("plane `code_ops`")),
        "the fold does not say where the ops facts went: {:?}",
        stats.notes
    );
}

/// The ops plane records what built it, as the code plane does (#39). Without
/// it a reader of `<name>_ops` cannot tell whether those facts predate a
/// change to the Compose, Kubernetes or Terraform reader that produced them —
/// and the code plane's stamp says nothing about them.
#[test]
fn the_ops_plane_records_the_plugin_set_that_built_it() {
    let (tree, db, plugins) = ops_fixture("ops-builtby", true);
    // A rebuild, not a fold: the stamp is written where a whole tree was
    // reparsed, which is the only point at which it is true of the plane.
    resync(&db, "code", &tree.host(), &plugins, "test", "r0").unwrap();

    let stamp = |plane: &str| -> Vec<String> {
        let props = db.plane(plane).unwrap().properties().unwrap();
        match props.get(super::ledger::BUILT_BY_PROP).map(|d| &d.value) {
            Some(dr_strange_core::PropValue::List(v)) => v
                .iter()
                .map(|p| match p {
                    dr_strange_core::PropValue::Str(s) => s.clone(),
                    other => format!("{other:?}"),
                })
                .collect(),
            other => panic!("plane `{plane}` records no plugin set: {other:?}"),
        }
    };
    assert_eq!(
        stamp("code_ops"),
        stamp("code"),
        "both planes came out of one pass over one plugin set, so they must \
         record the same one"
    );
}

/// Nothing asks for the plane, so a tree with no manifests must not leave an
/// empty one behind.
#[test]
fn a_tree_with_no_manifests_leaves_no_ops_plane() {
    let (tree, db, plugins) = ops_fixture("ops-none", false);
    fold(&db, &tree, &plugins, "c0");
    assert!(db.plane("code_ops").is_err());
}

/// The ops plane is reconciled, not appended to: the last manifest leaving the
/// tree takes its workloads with it, exactly as a deleted source file does.
#[test]
fn a_manifest_leaving_the_tree_takes_its_workloads_with_it() {
    let (tree, db, plugins) = ops_fixture("ops-gone", true);
    fold(&db, &tree, &plugins, "c0");
    assert!(
        db.plane("code_ops")
            .unwrap()
            .node_by_key("svc:stack.compose")
            .unwrap()
            .is_some()
    );

    std::fs::remove_file(tree.0.join("stack.compose")).unwrap();
    fold(&db, &tree, &plugins, "c1");
    assert!(
        db.plane("code_ops")
            .unwrap()
            .node_by_key("svc:stack.compose")
            .unwrap()
            .is_none(),
        "the workload outlived the manifest that declared it"
    );
}

/// The convergence requirement: folding a repository file-by-file must land
/// on the same graph as digesting it whole. Today it does not — a per-file
/// fold assembles alone, so cross-file resolution differs.
#[test]
fn folds_converge_with_full_rebuild() {
    let tree = Tree::new("p0-drift");
    tree.write("a.xx", "f->h\n");
    tree.write("b.xx", "h\n");
    let plugins = || Plugins::from_handlers(vec![Box::new(XLang)]);

    // Full: everything in one delta — the whole-tree digest.
    let full = dr_strange_core::Database::in_memory().unwrap();
    full.create_plane("code", Properties::new()).unwrap();
    let delta = CommitDelta {
        changed: vec!["a.xx".to_string(), "b.xx".to_string()],
        ..Default::default()
    };
    sync_paths(&full, "code", &tree.host(), &delta, &plugins(), "t", "c0").unwrap();

    // Folded: the same files arriving one commit at a time.
    let folded = dr_strange_core::Database::in_memory().unwrap();
    folded.create_plane("code", Properties::new()).unwrap();
    for f in ["b.xx", "a.xx"] {
        let delta = CommitDelta {
            changed: vec![f.to_string()],
            ..Default::default()
        };
        sync_paths(&folded, "code", &tree.host(), &delta, &plugins(), "t", f).unwrap();
    }

    assert_eq!(
        graph_shape(&full, "code"),
        graph_shape(&folded, "code"),
        "a fold-built plane must equal the digest-built plane"
    );
}

// ---- reading a repository's history (repo.rs) ----------------------------

/// A stand-in for the `git` plugin. It asserts the one thing the host owns:
/// that the view it is handed is rooted at the **git directory** — which the
/// ordinary tree walk hides from every other handler — and it produces the
/// same shapes the real plugin does.
struct FakeGit;

impl Preprocessor for FakeGit {
    fn manifest(&self) -> Manifest {
        Manifest {
            name: REPO_PLUGIN.into(),
            version: "1".into(),
            extensions: Vec::new(),
            logo: None,
            build: None,
            source: None,
        }
    }

    fn preprocess(&self, _input: &Input<'_>, host: &dyn Host) -> Result<Preprocessed> {
        let head = String::from_utf8(host.read("HEAD")?).unwrap();
        let listing = host.list("")?;
        let mut out = Preprocessed::default();
        out.report.notes.push(format!(
            "HEAD said {head:?}; the git directory holds {}",
            listing.join(", ")
        ));
        out.nodes.push(DigestNode {
            key: "commit:aaa".into(),
            label: "Commit".into(),
            extra_labels: Vec::new(),
            props: Default::default(),
        });
        out.nodes.push(DigestNode {
            key: "branch:refs/heads/main".into(),
            label: "Branch".into(),
            extra_labels: Vec::new(),
            props: Default::default(),
        });
        out.edges.push(DigestEdge {
            src: "branch:refs/heads/main".into(),
            dst: "commit:aaa".into(),
            ty: "TIP".into(),
            props: Default::default(),
        });
        Ok(out)
    }
}

fn repo_tree(name: &str) -> Tree {
    let tree = Tree::new(name);
    tree.write("src/main.rs", "fn main() {}");
    tree.write(".git/HEAD", "ref: refs/heads/main\n");
    tree.write(".git/refs/heads/main", "aaa\n");
    tree.write(".git/objects/aa/aaaa", "an object");
    tree
}

/// The point of the whole arrangement: the history plugin sees the git
/// directory — which no other handler can — and sees nothing else.
#[test]
fn the_history_plugin_is_rooted_at_the_git_directory() {
    let tree = repo_tree("gitdir");
    let plugins = Plugins::from_handlers(vec![Box::new(FakeGit)]);

    let facts = route_repository(&tree.0, &plugins)
        .unwrap()
        .expect("a repository");
    let said = facts.report.notes.join(" ");
    assert!(said.contains("ref: refs/heads/main"), "{said}");
    assert!(said.contains("refs/heads/main"), "{said}");
    assert!(
        said.contains("objects/aa/aaaa"),
        "the object store is listed, though the ordinary walk hides it: {said}"
    );
    assert!(
        !said.contains("main.rs"),
        "and the working tree is not this plugin's business: {said}"
    );

    // Stamped like every other handler's output, through the same path.
    let stamp = facts.nodes[0].props.get("_generated_by").map(|d| &d.value);
    assert_eq!(
        stamp,
        Some(&PropValue::Str("git@1".into())),
        "a parsed fact is separable from a model's guess"
    );
}

/// The ordinary walk still hides `.git` from everything else — the grant runs
/// one way only.
#[test]
fn the_tree_router_still_cannot_see_the_git_directory() {
    let tree = repo_tree("gitdir-hidden");
    let listed = tree.host().list("").unwrap();
    assert!(listed.iter().any(|p| p.ends_with("main.rs")));
    assert!(!listed.iter().any(|p| p.starts_with(".git")), "{listed:?}");
}

#[test]
fn a_directory_with_no_repository_reads_no_history() {
    let tree = Tree::new("norepo");
    tree.write("a.rs", "fn main() {}");
    let plugins = Plugins::from_handlers(vec![Box::new(FakeGit)]);
    assert!(route_repository(&tree.0, &plugins).unwrap().is_none());
    assert!(matches!(git_dir(&tree.0), GitDir::None));
}

/// A linked worktree's `.git` is a *file* pointing somewhere outside the
/// directory being digested. Named rather than ignored: its history really is
/// unreadable from here, and silence would read as "it has none".
#[test]
fn a_linked_worktree_says_why_its_history_is_out_of_reach() {
    let tree = Tree::new("worktree");
    tree.write(".git", "gitdir: /elsewhere/.git/worktrees/w\n");
    match git_dir(&tree.0) {
        GitDir::Elsewhere(why) => assert!(why.contains("worktree"), "{why}"),
        _ => panic!("a `.git` file is not a git directory"),
    }
    let plugins = Plugins::from_handlers(vec![Box::new(FakeGit)]);
    assert!(route_repository(&tree.0, &plugins).unwrap().is_none());
}

/// A repository with no history plugin installed is not an error: the digest
/// that just ran is not diminished by it, and the caller says so once.
#[test]
fn a_repository_with_no_history_plugin_is_not_a_failure() {
    let tree = repo_tree("noplugin");
    assert!(route_repository(&tree.0, &probe()).unwrap().is_none());
}

#[test]
fn the_history_plane_sits_beside_the_code_plane() {
    assert_eq!(plane_name("dr-strange"), "dr-strange_git");
}

// ---- writing history -----------------------------------------------------

fn history_facts(tip: &str, commits: &[&str]) -> Preprocessed {
    let mut out = Preprocessed::default();
    let stamped = |key: &str, label: &str, extra: &[(&str, PropValue)]| {
        let mut props = Properties::new();
        props.insert(
            "_generated_by".into(),
            PropDesc::new(PropValue::Str("git@1".into())),
        );
        for (k, v) in extra {
            props.insert((*k).into(), PropDesc::new(v.clone()));
        }
        DigestNode {
            key: key.into(),
            label: label.into(),
            extra_labels: Vec::new(),
            props,
        }
    };
    for (i, sha) in commits.iter().enumerate() {
        out.nodes.push(stamped(
            &format!("commit:{sha}"),
            "Commit",
            &[("sha", PropValue::Str((*sha).into()))],
        ));
        if let Some(parent) = commits.get(i + 1) {
            out.edges.push(DigestEdge {
                src: format!("commit:{sha}"),
                dst: format!("commit:{parent}"),
                ty: "PARENT".into(),
                props: Properties::new(),
            });
        }
    }
    out.nodes.push(stamped(
        "branch:refs/heads/main",
        "Branch",
        &[("tip", PropValue::Str(tip.into()))],
    ));
    out.edges.push(DigestEdge {
        src: "branch:refs/heads/main".into(),
        dst: format!("commit:{tip}"),
        ty: "TIP".into(),
        props: Properties::new(),
    });
    out
}

fn history_db() -> dr_strange_core::Database {
    let db = dr_strange_core::Database::in_memory().unwrap();
    db.create_plane("code_git", Properties::new()).unwrap();
    db
}

#[test]
fn history_is_written_once_and_re_reading_it_changes_nothing() {
    let db = history_db();
    let facts = history_facts("b", &["b", "a"]);

    let first = write_history(&db, "code_git", &facts).unwrap();
    assert_eq!(first.nodes_created, 3);
    assert_eq!(first.edges_created, 2);

    // The same repository, read again. A commit is immutable and a branch has
    // not moved, so a second digest is not supposed to touch anything.
    let again = write_history(&db, "code_git", &facts).unwrap();
    assert_eq!(again.nodes_created, 0);
    assert_eq!(again.nodes_patched, 0);
    assert_eq!(again.edges_created, 0);
    assert_eq!(again.edges_deleted, 0);
    let plane = db.plane("code_git").unwrap();
    assert_eq!(plane.catalog().unwrap().node_count, 3);
}

/// The one thing that does change between digests: a branch moves. Its
/// property is rewritten and its single `TIP` is replaced — not accumulated.
#[test]
fn a_branch_that_moved_is_patched_and_its_tip_replaced() {
    let db = history_db();
    write_history(&db, "code_git", &history_facts("b", &["b", "a"])).unwrap();
    let stats = write_history(&db, "code_git", &history_facts("c", &["c", "b", "a"])).unwrap();

    assert_eq!(stats.nodes_created, 1, "the new commit");
    assert_eq!(stats.nodes_patched, 1, "the branch");
    assert_eq!(stats.edges_created, 2, "the new PARENT, and the moved TIP");
    assert_eq!(stats.edges_deleted, 1, "the TIP it no longer has");

    let plane = db.plane("code_git").unwrap();
    let branch = plane
        .node_by_key("branch:refs/heads/main")
        .unwrap()
        .unwrap();
    assert_eq!(
        branch.properties.get("tip").map(|d| &d.value),
        Some(&PropValue::Str("c".into()))
    );
    let tips: Vec<_> = plane
        .neighbors(branch.id, dr_strange_core::Dir::Out, Some("TIP"))
        .unwrap();
    assert_eq!(tips.len(), 1, "one tip, not one per digest");
}

/// A key the plane holds on a node this plugin does not own — a model's, a
/// document's — is left alone. Shadowing it would steal the key, and the
/// count is reported rather than swallowed.
#[test]
fn a_key_owned_by_something_else_is_skipped_rather_than_stolen() {
    let db = history_db();
    let plane = db.plane("code_git").unwrap();
    let mut txn = plane.write().unwrap();
    txn.bulk_load(
        vec![dr_strange_core::BulkNode {
            external_key: Some("commit:b"),
            labels: &["Idea"],
            props: Properties::new(),
        }],
        Vec::new(),
    )
    .unwrap();
    txn.commit().unwrap();

    let stats = write_history(&db, "code_git", &history_facts("b", &["b", "a"])).unwrap();
    assert_eq!(stats.nodes_skipped, 1);
    assert_eq!(stats.nodes_created, 2, "the other commit and the branch");
    let held = plane.node_by_key("commit:b").unwrap().unwrap();
    assert_eq!(held.labels, vec!["Idea".to_string()], "untouched");
}

/// A build manifest is named, not extensioned. The host dispatches it to a
/// plugin installed under a reserved name — the statement `.git` → `git`
/// already makes — and leaves it exactly where it was when nothing is
/// installed under that name. Nothing is guessed either way.
mod manifests {
    use super::*;

    /// Claims nothing by extension: it is reached only by name.
    struct Deps;

    impl Preprocessor for Deps {
        fn manifest(&self) -> Manifest {
            Manifest {
                name: "deps".into(),
                version: "1".into(),
                extensions: Vec::new(),
                logo: None,
                build: None,
                source: None,
            }
        }

        fn preprocess(&self, input: &Input<'_>, _host: &dyn Host) -> Result<Preprocessed> {
            let mut out = Preprocessed::default();
            let Input::Files { paths } = input else {
                return Ok(out);
            };
            for path in *paths {
                out.nodes.push(DigestNode {
                    key: format!("deps::{path}"),
                    label: "Manifest".into(),
                    extra_labels: Vec::new(),
                    props: Default::default(),
                });
            }
            Ok(out)
        }
    }

    fn tree(name: &str) -> Tree {
        let t = Tree::new(name);
        t.write("package.json", "{}")
            .write("go.mod", "module m\n")
            .write("pyproject.toml", "[project]\n")
            .write("src/lib.rs", "pub fn only() {}");
        t
    }

    #[test]
    fn a_named_manifest_reaches_the_plugin_reserved_for_it() {
        let t = tree("named");
        let plugins = Plugins::from_handlers(vec![Box::new(Deps), Box::new(Probe)]);
        let out = route_tree(&t.host(), None, &plugins).unwrap();
        let keys: Vec<&str> = out.nodes.iter().map(|n| n.key.as_str()).collect();
        assert!(keys.contains(&"deps::package.json"), "{keys:?}");
        assert!(keys.contains(&"deps::go.mod"), "{keys:?}");
        // A `.toml` by extension, a dependency declaration by name: the name
        // wins, because only the plugin that knows the format can say so.
        assert!(keys.contains(&"deps::pyproject.toml"), "{keys:?}");
        // Everything else routes exactly as it did.
        assert!(keys.contains(&"probe::src/lib.rs"), "{keys:?}");
    }

    #[test]
    fn with_no_such_plugin_installed_a_manifest_is_read_as_before() {
        let t = tree("absent");
        let out = route_tree(&t.host(), None, &probe()).unwrap();
        assert!(
            out.nodes.iter().all(|n| n.key.starts_with("probe::")),
            "{:?}",
            out.nodes.iter().map(|n| &n.key).collect::<Vec<_>>()
        );
        // Read as prose, and the one extension nothing claims is named.
        assert!(
            out.report.unclaimed.iter().any(|u| u.starts_with(".mod")),
            "{:?}",
            out.report.unclaimed
        );
    }

    /// Two handlers naming one *foreign* package is the join a manifest
    /// exists to make, not a bug: `External` asserts the key names something
    /// outside the tree, and two handlers asserting it agree. Two handlers
    /// claiming one declaration still collide — the case the rule was
    /// written for, and the one its own test still covers.
    #[test]
    fn two_handlers_naming_one_foreign_package_agree_rather_than_collide() {
        /// Mints `express` twice over: as an import does, and as a manifest
        /// does, the second knowing something the first did not.
        struct Twice(&'static str, bool);
        impl Preprocessor for Twice {
            fn manifest(&self) -> Manifest {
                Manifest {
                    name: self.0.into(),
                    version: "1".into(),
                    extensions: vec![if self.0 == "importer" { "aa" } else { "bb" }.into()],
                    logo: None,
                    build: None,
                    source: None,
                }
            }
            fn preprocess(&self, _i: &Input<'_>, _h: &dyn Host) -> Result<Preprocessed> {
                let mut props = dr_strange_core::Properties::new();
                if self.1 {
                    props.insert(
                        "version".into(),
                        dr_strange_core::PropDesc::new(dr_strange_core::PropValue::Str(
                            "^4.18.2".into(),
                        )),
                    );
                }
                Ok(Preprocessed {
                    nodes: vec![DigestNode {
                        key: "express".into(),
                        label: "Package".into(),
                        extra_labels: vec!["External".into()],
                        props,
                    }],
                    ..Default::default()
                })
            }
        }

        for (first, second) in [(false, true), (true, false)] {
            let t = Tree::new(&format!("standin-{first}"));
            t.write("a.aa", "x").write("b.bb", "y");
            let plugins = Plugins::from_handlers(vec![
                Box::new(Twice("importer", first)),
                Box::new(Twice("deps", second)),
            ]);
            let out = route_tree(&t.host(), None, &plugins).unwrap();
            let nodes: Vec<&DigestNode> = out.nodes.iter().filter(|n| n.key == "express").collect();
            assert_eq!(nodes.len(), 1, "one package, one node");
            assert!(
                nodes[0].props.contains_key("version"),
                "the richer node survives whichever arrived first"
            );
            assert!(
                out.report.collisions.is_empty(),
                "not a bug: {:?}",
                out.report.collisions
            );
        }
    }

    /// A declaration and a stand-in for one key meet whichever order the two
    /// handlers run in.
    ///
    /// Handler order is install order, read from the plugin store, which no
    /// plugin author can see: while this rule applied only to a stand-in
    /// arriving second, `java` installed after `xml` lost its real `Method`
    /// declarations to the stand-ins a MyBatis mapper writes for them.
    #[test]
    fn a_declaration_outranks_a_standin_in_either_order() {
        const KEY: &str = "com.example.Mapper.find";

        /// One key, minted either as the parser that read the method or as
        /// the reader that only knows the method's name.
        struct Mint {
            name: &'static str,
            ext: &'static str,
            declares: bool,
        }

        impl Preprocessor for Mint {
            fn manifest(&self) -> Manifest {
                Manifest {
                    name: self.name.into(),
                    version: "1".into(),
                    extensions: vec![self.ext.into()],
                    logo: None,
                    build: None,
                    source: None,
                }
            }

            fn preprocess(&self, _i: &Input<'_>, _h: &dyn Host) -> Result<Preprocessed> {
                let mut props = dr_strange_core::Properties::new();
                let mut extra_labels = Vec::new();
                if self.declares {
                    props.insert(
                        "signature".into(),
                        dr_strange_core::PropDesc::new(dr_strange_core::PropValue::Str(
                            "find(Long)".into(),
                        )),
                    );
                } else {
                    extra_labels.push("Mapped".to_string());
                    extra_labels.push("External".to_string());
                }
                Ok(Preprocessed {
                    nodes: vec![DigestNode {
                        key: KEY.into(),
                        label: "Method".into(),
                        extra_labels,
                        props,
                    }],
                    ..Default::default()
                })
            }
        }

        for declares_first in [true, false] {
            let t = Tree::new(&format!("standin-decl-{declares_first}"));
            t.write("a.one", "x").write("b.two", "y");
            let plugins = Plugins::from_handlers(vec![
                Box::new(Mint {
                    name: "first",
                    ext: "one",
                    declares: declares_first,
                }),
                Box::new(Mint {
                    name: "second",
                    ext: "two",
                    declares: !declares_first,
                }),
            ]);
            let out = route_tree(&t.host(), None, &plugins).unwrap();
            let nodes: Vec<&DigestNode> = out.nodes.iter().filter(|n| n.key == KEY).collect();
            assert_eq!(nodes.len(), 1, "one method, one node");
            assert!(
                nodes[0].props.contains_key("signature"),
                "the declaration survives, declares_first={declares_first}"
            );
            assert!(
                !nodes[0].extra_labels.iter().any(|l| l == "External"),
                "and is not left merely asserted: {:?}",
                nodes[0].extra_labels
            );
            assert!(
                nodes[0].extra_labels.iter().any(|l| l == "Mapped"),
                "what else the stand-in asserted is kept: {:?}",
                nodes[0].extra_labels
            );
            assert!(
                out.report.collisions.is_empty(),
                "a stand-in is not a collision: {:?}",
                out.report.collisions
            );
        }
    }

    /// An explicit `--handler` outranks the filename, as it outranks the
    /// extension: the operator's statement is the most explicit one there is.
    #[test]
    fn an_explicit_handler_still_wins() {
        let t = tree("explicit");
        let plugins = Plugins::from_handlers(vec![Box::new(Deps), Box::new(Probe)]);
        let out = route_tree(&t.host(), Some("probe"), &plugins).unwrap();
        assert!(
            out.nodes.iter().all(|n| n.key.starts_with("probe::")),
            "{:?}",
            out.nodes.iter().map(|n| &n.key).collect::<Vec<_>>()
        );
    }
}

/// The `[plugins]` file knobs reach the limits the way the environment's do:
/// a deadline in seconds (`0` off) and a shared budget in MiB (`0` default),
/// with an empty environment so the file alone decides.
#[cfg(feature = "plugins")]
#[test]
fn the_config_knobs_set_the_deadline_and_the_shared_budget() {
    let none = |_: &str| None;
    let limits = Plugins::limits_from(&PluginConfig::default(), none).unwrap();
    let defaults = Limits::default();
    assert_eq!(limits.deadline, defaults.deadline);
    assert_eq!(limits.total_memory_bytes, defaults.total_memory_bytes);

    let limits = Plugins::limits_from(
        &PluginConfig {
            deadline_secs: Some(7),
            total_memory_mb: Some(512),
            ..Default::default()
        },
        none,
    )
    .unwrap();
    assert_eq!(limits.deadline, Some(std::time::Duration::from_secs(7)));
    assert_eq!(limits.total_memory_bytes, Some(512 << 20));

    let limits = Plugins::limits_from(
        &PluginConfig {
            deadline_secs: Some(0),
            total_memory_mb: Some(0),
            ..Default::default()
        },
        none,
    )
    .unwrap();
    assert_eq!(limits.deadline, None, "0 switches the deadline off");
    assert_eq!(
        limits.total_memory_bytes, None,
        "0 means the default budget"
    );
}

/// `[plugins] hostcall_mb` reaches the limits in bytes, and `0` — like an
/// absent key — leaves wasmtime's own default in place.
#[cfg(feature = "plugins")]
#[test]
fn the_config_hostcall_budget_reaches_the_limits() {
    let none = |_: &str| None;
    let limits = Plugins::limits_from(&PluginConfig::default(), none).unwrap();
    assert_eq!(limits.hostcall_bytes, None, "absent keeps the default");

    let limits = Plugins::limits_from(
        &PluginConfig {
            hostcall_mb: Some(1024),
            ..Default::default()
        },
        none,
    )
    .unwrap();
    assert_eq!(limits.hostcall_bytes, Some(1024 << 20));

    let limits = Plugins::limits_from(
        &PluginConfig {
            hostcall_mb: Some(0),
            ..Default::default()
        },
        none,
    )
    .unwrap();
    assert_eq!(limits.hostcall_bytes, None, "0 means the default");
}

/// The two environment knobs land on the limits over the file's values,
/// `0` disables what it can, and a value that is not a number is refused by
/// name rather than kept as a default the operator did not choose. The
/// variables are handed in through the lookup seam, not set on the process:
/// every test that loads plugins reads them, and a set-and-clear here raced
/// the config test above.
#[cfg(feature = "plugins")]
#[test]
fn the_environment_knobs_set_the_deadline_and_the_shared_budget() {
    let env = |deadline: &'static str, total: &'static str| {
        move |name: &str| match name {
            ENV_PLUGIN_DEADLINE_SECS => Some(deadline.to_string()),
            ENV_PLUGIN_TOTAL_MEMORY_MB => Some(total.to_string()),
            _ => None,
        }
    };
    let file = PluginConfig {
        deadline_secs: Some(30),
        total_memory_mb: Some(64),
        ..Default::default()
    };
    let limits = Plugins::limits_from(&file, env(" 7 ", "512")).unwrap();
    assert_eq!(limits.deadline, Some(std::time::Duration::from_secs(7)));
    assert_eq!(limits.total_memory_bytes, Some(512 << 20));

    let limits = Plugins::limits_from(&file, env("0", "0")).unwrap();
    assert_eq!(limits.deadline, None, "0 switches the deadline off");
    assert_eq!(
        limits.total_memory_bytes, None,
        "0 means the default budget"
    );

    let limits = Plugins::limits_from(&file, env("", "")).unwrap();
    assert_eq!(
        limits.deadline,
        Some(std::time::Duration::from_secs(30)),
        "an empty variable leaves the file's value"
    );

    let err = Plugins::limits_from(&file, env("soon", "1"))
        .unwrap_err()
        .to_string();
    assert!(err.contains(ENV_PLUGIN_DEADLINE_SECS), "{err}");
}

/// The report reconstructs the reported repository (issue #36): a
/// `.dockerignore` excluding `src/` leaves almost nothing, and the report says
/// which file and which pattern did it.
#[test]
fn the_report_names_the_file_and_pattern_that_withheld_the_source() {
    let t = Tree::new("report-blame");
    t.write("README.md", "# hi")
        .write("src/a.rs", "fn a() {}")
        .write("src/b.rs", "fn b() {}")
        .write("src/deep/c.rs", "fn c() {}")
        .write(".dockerignore", "src/\n");

    // With `.dockerignore` honoured, the source is gone.
    let on = LocalFiles::with_policy(
        &t.0,
        IgnorePolicy {
            dockerignore: true,
            ..IgnorePolicy::default()
        },
    )
    .unwrap();
    let r = on.report().unwrap();
    // `.dockerignore` is itself a dotfile, so it is below the hidden floor and
    // is not its own denominator: README plus the three sources.
    assert_eq!(r.total, 4, "floor is README and the 3 sources");
    assert_eq!(
        r.admitted.len(),
        1,
        "only README survives: {:?}",
        r.admitted
    );
    assert_eq!(r.skipped.len(), 3, "the three sources were withheld");

    // Every one of them is blamed on the file and the pattern as written.
    for s in &r.skipped {
        let SkipReason::Rule(rule) = &s.reason else {
            panic!("expected an ignore rule, got {}", s.reason);
        };
        assert_eq!(rule.file, std::path::Path::new(".dockerignore"));
        assert_eq!(rule.pattern, "src/");
    }
    assert_eq!(
        r.culprits(),
        vec![(std::path::PathBuf::from(".dockerignore"), 3)],
        "the warning has one file to name"
    );
    assert!(
        (r.skipped_share() - 0.75).abs() < 1e-9,
        "{}",
        r.skipped_share()
    );

    // With it off — the new default — nothing is withheld at all.
    let off = LocalFiles::with_policy(
        &t.0,
        IgnorePolicy {
            dockerignore: false,
            ..IgnorePolicy::default()
        },
    )
    .unwrap();
    let r = off.report().unwrap();
    assert_eq!(r.total, 4);
    assert_eq!(r.admitted.len(), 4, "{:?}", r.admitted);
    assert_eq!(r.skipped.len(), 0);
    assert_eq!(r.skipped_share(), 0.0);
}

/// Two ignore files, and each withheld file is blamed on the right one.
#[test]
fn the_nearest_ignore_file_is_the_one_blamed() {
    let t = Tree::new("report-two");
    t.write("keep.rs", "fn k() {}")
        .write("gen/out.rs", "fn g() {}")
        .write("web/tmp.rs", "fn t() {}")
        .write(".gitignore", "gen/\n")
        .write("web/.gitignore", "tmp.rs\n");

    let r = t.host().report().unwrap();
    let mut blamed: Vec<(String, String)> = r
        .skipped
        .iter()
        .map(|s| match &s.reason {
            SkipReason::Rule(r) => (r.file.display().to_string(), r.pattern.clone()),
            other => panic!("expected an ignore rule, got {other}"),
        })
        .collect();
    blamed.sort();
    blamed.dedup();
    assert_eq!(
        blamed,
        vec![
            (".gitignore".to_string(), "gen/".to_string()),
            ("web/.gitignore".to_string(), "tmp.rs".to_string()),
        ]
    );
    // Both files are named, each with its own count.
    assert_eq!(r.culprits().len(), 2);
}

/// drsg's own floor is not the project's doing, so it is below the denominator
/// and never warned about — otherwise every repository with a `node_modules/`
/// would look catastrophically over-excluded.
#[test]
fn the_builtin_floor_is_not_counted_against_the_project() {
    let t = Tree::new("report-floor");
    t.write("src/a.rs", "fn a() {}")
        .write("node_modules/dep/index.js", "x")
        .write("target/debug/thing", "x")
        .write(".hidden/secret.rs", "fn s() {}");

    let r = t.host().report().unwrap();
    assert_eq!(r.total, 1, "only src/a.rs is above the floor");
    assert_eq!(r.admitted.len(), 1);
    assert_eq!(r.skipped.len(), 0, "nothing the project asked for");
    assert_eq!(r.skipped_share(), 0.0, "and so no warning");
}

/// The default policy reads `.gitignore` and not `.dockerignore` (issue #36).
///
/// Pinned on `IgnorePolicy::default()` itself rather than an explicit policy,
/// because the default is what every digest uses and what changed — and nothing
/// asserted the old behaviour, which is part of why it shipped unnoticed.
#[test]
fn the_default_policy_reads_gitignore_and_not_dockerignore() {
    assert!(IgnorePolicy::default().gitignore);
    assert!(!IgnorePolicy::default().dockerignore);

    let t = Tree::new("default-policy");
    t.write("src/kept.rs", "fn k() {}")
        .write("gen/dropped.rs", "fn d() {}")
        .write(".gitignore", "gen/\n")
        .write(".dockerignore", "src/\n");

    let listed = t.host().list("").unwrap();
    assert!(
        listed.iter().any(|f| f == "src/kept.rs"),
        "`.dockerignore` must not withhold the source: {listed:?}"
    );
    assert!(
        !listed.iter().any(|f| f == "gen/dropped.rs"),
        "`.gitignore` is still obeyed: {listed:?}"
    );

    // And the opt-in still works for anyone who wants it.
    let opted_in = LocalFiles::with_policy(
        &t.0,
        IgnorePolicy {
            dockerignore: true,
            ..IgnorePolicy::default()
        },
    )
    .unwrap();
    assert!(
        !opted_in
            .list("")
            .unwrap()
            .iter()
            .any(|f| f == "src/kept.rs"),
        "opted in, it withholds again"
    );
}

/// The names an operator writes in `--ignore-files` or `[digest]
/// ignore_files`, and what each one turns on.
#[test]
fn ignore_file_names_map_to_the_policy_and_a_typo_is_refused() {
    let only_git = IgnorePolicy::from_names(&["gitignore"]).unwrap();
    assert!(only_git.gitignore && !only_git.dockerignore);
    assert_eq!(only_git.names(), vec!["gitignore"]);

    let both = IgnorePolicy::from_names(&["gitignore", "dockerignore"]).unwrap();
    assert!(both.gitignore && both.dockerignore);
    assert_eq!(both.names(), vec!["gitignore", "dockerignore"]);

    // An empty list is a real answer: honour none of them.
    let none = IgnorePolicy::from_names::<&str>(&[]).unwrap();
    assert!(!none.gitignore && !none.dockerignore);
    assert!(none.names().is_empty());
    // drsg's own floor is untouched by it — this is not `--no-ignore`.
    assert!(none.hidden && none.builtin_dirs);

    // A typo that silently read different files is the failure this setting
    // exists to end, so it is an error rather than a skipped entry.
    let err = IgnorePolicy::from_names(&["gitignore", "dockerignor"])
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("`dockerignor` is not an ignore-file name"),
        "{err}"
    );
    assert!(
        err.contains("dockerignore"),
        "it names the valid ones: {err}"
    );
}

/// drsg's own store and log are below the floor, so a bare `digest .` in the
/// directory it writes to does not read its own output back (issue #38).
///
/// Before this, `logs/drsg.log.<date>` was read as *prose*, which meant a
/// pure-code tree demanded a chat provider it had no use for.
#[test]
fn drsg_does_not_ingest_its_own_store_or_log() {
    let t = Tree::new("own-artifacts");
    t.write("src/a.rs", "fn a() {}")
        .write("logs/drsg.log.2026-09-26", "INFO opened database")
        .write("graph.drsg/wal", "binary-ish")
        .write("graph.drsg/LOCK", "")
        .write("graph.drsg.hnsw", "sidecar")
        .write("graph.drsg.bm25", "sidecar")
        .write("other.drsg", "a store someone named differently");

    let listed = t.host().list("").unwrap();
    assert_eq!(
        listed,
        vec!["src/a.rs".to_string()],
        "only the source is readable: {listed:?}"
    );

    // And the floor is what excluded them, so they are not counted against the
    // project the way an ignore rule would be.
    let r = t.host().report().unwrap();
    assert_eq!(r.total, 1);
    assert_eq!(r.skipped.len(), 0);
}

/// Run git in `dir`, isolated from the user's configuration.
fn git_in(dir: &std::path::Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("git runs")
        .success();
    assert!(ok, "git {args:?} failed in {}", dir.display());
}

/// `tracked_only` reads what git has taken responsibility for, and nothing else
/// (issue #38): a generated report sitting untracked in a working tree is
/// neither ignored nor source, and it was landing in the graph under a plane
/// that named a commit the file had never been in.
#[test]
fn tracked_only_reads_the_index_not_the_working_tree() {
    let t = Tree::new("tracked-only");
    t.write("src/committed.rs", "fn c() {}")
        .write("src/also_committed.rs", "fn a() {}");
    git_in(&t.0, &["init", "-q", "-b", "main"]);
    git_in(&t.0, &["add", "-A"]);
    git_in(&t.0, &["commit", "-qm", "init"]);

    // Added after the commit: not ignored, not tracked.
    t.write("src/generated_report.md", "# generated")
        .write("src/untracked.rs", "fn u() {}");
    // And a tracked file edited but not committed: still read, in its working
    // form, because the index knows the path.
    t.write("src/committed.rs", "fn c() {}\nfn added_since() {}");

    let all = t.host().list("").unwrap();
    assert!(
        all.contains(&"src/untracked.rs".to_string()),
        "the default reads the working tree: {all:?}"
    );

    let tracked = LocalFiles::with_policy(
        &t.0,
        IgnorePolicy {
            tracked_only: true,
            ..IgnorePolicy::default()
        },
    )
    .unwrap();
    let listed = tracked.list("").unwrap();
    assert_eq!(
        listed,
        vec![
            "src/also_committed.rs".to_string(),
            "src/committed.rs".to_string()
        ],
        "only what the index holds: {listed:?}"
    );
    // The working tree's bytes, for a path the index knows.
    let body = String::from_utf8(tracked.read("src/committed.rs").unwrap()).unwrap();
    assert!(
        body.contains("added_since"),
        "a tracked file is read as it stands: {body}"
    );
    // And a file it would not list, it will not read.
    assert!(tracked.read("src/untracked.rs").is_err());
}

/// "Tracked only" has no meaning outside a repository, so it refuses instead of
/// quietly reading nothing — which would be this bug inverted.
#[test]
fn tracked_only_refuses_a_directory_that_is_not_a_repository() {
    let t = Tree::new("tracked-no-repo");
    t.write("src/a.rs", "fn a() {}");
    let host = LocalFiles::with_policy(
        &t.0,
        IgnorePolicy {
            tracked_only: true,
            ..IgnorePolicy::default()
        },
    )
    .unwrap();
    let err = format!("{:#}", host.list("").unwrap_err());
    assert!(
        err.contains("--tracked-only needs a git repository"),
        "{err}"
    );
}

/// The two reasons a file can be withheld are kept apart.
///
/// Caught by the flags meeting: with `tracked_only` on, an untracked file was
/// being blamed on `(configured ignore pattern)` and warned about as an ignore
/// rule. Nothing ignored it — the operator asked for it — so it is neither
/// blamed nor counted toward the over-exclusion warning.
#[test]
fn an_untracked_file_is_not_blamed_on_an_ignore_rule() {
    let t = Tree::new("skip-reasons");
    t.write("kept.rs", "fn k() {}")
        .write("gen/dropped.rs", "fn d() {}")
        .write(".gitignore", "gen/\n");
    git_in(&t.0, &["init", "-q", "-b", "main"]);
    git_in(&t.0, &["add", "-A"]);
    git_in(&t.0, &["commit", "-qm", "init"]);
    t.write("untracked.rs", "fn u() {}");

    let host = LocalFiles::with_policy(
        &t.0,
        IgnorePolicy {
            tracked_only: true,
            ..IgnorePolicy::default()
        },
    )
    .unwrap();
    let r = host.report().unwrap();

    let mut reasons: Vec<(String, String)> = r
        .skipped
        .iter()
        .map(|s| (s.path.display().to_string(), s.reason.to_string()))
        .collect();
    reasons.sort();
    assert_eq!(
        reasons,
        vec![
            (
                "gen/dropped.rs".to_string(),
                "`gen/` in .gitignore".to_string()
            ),
            ("untracked.rs".to_string(), "untracked".to_string()),
        ]
    );

    // Only the ignore rule counts toward the warning, and only it is blamed.
    assert_eq!(r.by_rule().count(), 1);
    assert_eq!(
        r.culprits(),
        vec![(std::path::PathBuf::from(".gitignore"), 1)]
    );
    // 1 rule-withheld of 3 above the floor — below the warning threshold, where
    // counting the untracked file too would have pushed it over.
    assert!(r.skipped_share() < 0.5, "{}", r.skipped_share());
}

/// `ClaimedOnly` lists what a handler claims and nothing else (issue #38): the
/// Markdown and PDFs a reporter watched take a plane from 346 nodes to 6,666.
#[test]
fn claimed_only_lists_code_and_not_the_documents_beside_it() {
    let t = Tree::new("claimed-only");
    t.write("src/a.aa", "aa source")
        .write("README.md", "# prose")
        .write("report.pdf", "%PDF-1.4 not really")
        .write("notes.txt", "loose notes")
        .write("data.mystery", "an extension nothing claims");

    let plugins = Plugins::from_handlers(vec![Box::new(AaLang)]);
    let host = t.host();
    // Everything is readable; the decorator narrows only what is *listed*.
    assert_eq!(host.list("").unwrap().len(), 5);

    let claimed = ClaimedOnly::new(&host, None, &plugins);
    assert_eq!(
        claimed.list("").unwrap(),
        vec!["src/a.aa".to_string()],
        "only the file a handler claims"
    );

    // `read` still answers for the rest: a handler pulls the files around the
    // one it was given, and narrowing that would break cross-file resolution.
    assert!(claimed.read("README.md").is_ok());
    assert_eq!(claimed.label(), host.label());
}

/// A parser that fails the way a wasm plugin trapping does: the whole route
/// returns an error, because one file's facts are not separable from the rest.
struct Trapping;

impl Preprocessor for Trapping {
    fn manifest(&self) -> Manifest {
        Manifest {
            name: "aa".into(),
            version: "1".into(),
            extensions: vec!["aa".into()],
            logo: None,
            build: None,
            source: None,
        }
    }

    fn preprocess(&self, _input: &Input<'_>, _host: &dyn Host) -> Result<Preprocessed> {
        anyhow::bail!("call stack exhausted")
    }
}

/// A rebuild that cannot route the tree leaves the plane it was going to
/// replace exactly as it was.
///
/// This is what dropping first cost: the rust plugin trapped on a cross-file
/// type cycle, `--force` had already dropped the plane, and the repository was
/// left with an empty graph that every later restart declined to refill —
/// `context`/`impact`/`trace` answering nothing for a day.
#[test]
fn a_rebuild_that_cannot_route_the_tree_keeps_the_plane_it_has() {
    let (tree, db, plugins) = sync_fixture("resync-trap");
    let before = key_id(&db, "a.aa::f").expect("the fixture built a plane");
    let edges_before = calls(&db, "b.aa::h");

    let trapping = Plugins::from_handlers(vec![Box::new(Trapping)]);
    let err = resync(&db, "code", &tree.host(), &trapping, "test", "r1")
        .expect_err("a trapping parser must fail the rebuild");
    assert!(
        format!("{err:#}").contains("routing the tree"),
        "the failure still names the stage: {err:#}"
    );

    // The plane, its nodes and its edges are all still there.
    assert_eq!(
        key_id(&db, "a.aa::f"),
        Some(before),
        "the rebuild dropped the plane before it knew it could refill it"
    );
    assert_eq!(calls(&db, "b.aa::h"), edges_before, "edges survived too");
    let props = db.plane("code").unwrap().properties().unwrap();
    assert!(
        !props.contains_key(dr_strange_core::compact::REBUILDING_PROP),
        "a plane that was never touched must not be marked as rebuilding"
    );

    // And the good parser still rebuilds it afterwards.
    resync(&db, "code", &tree.host(), &plugins, "test", "r2").unwrap();
    assert!(key_id(&db, "a.aa::f").is_some());
}

/// A manifest is claimed by *filename*, and the table that does it must not
/// let two plugins claim the same name — the first match would silently win.
#[test]
fn a_filename_claims_one_plugin_and_only_one() {
    // Compose, in every spelling the tool itself accepts, and case-folded
    // because the lookup lowercases.
    for name in [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yaml",
        "docker-compose.yml",
        "docker-compose.override.yml",
        "DOCKER-COMPOSE.YML",
    ] {
        assert_eq!(
            manifest_plugin_for(&format!("deploy/{name}")),
            Some("compose"),
            "{name}"
        );
    }
    assert_eq!(manifest_plugin_for("package.json"), Some("deps"));
    for name in ["prometheus.yml", "prometheus.yaml", "PROMETHEUS.YML"] {
        assert_eq!(
            manifest_plugin_for(&format!("deploy/{name}")),
            Some("prometheus"),
            "{name}"
        );
    }

    // A YAML file that is not a Compose file is claimed by nobody, which is
    // the whole reason this routes by name instead of by extension. A
    // Prometheus *rule* file is in that set on purpose: it has no fixed name,
    // and the configuration that loads it names it instead.
    for name in [
        "k8s/deployment.yaml",
        ".github/workflows/ci.yml",
        "chart/values.yaml",
        "compose.yaml.bak",
        "deploy/rules/api.yml",
        "deploy/alerts.yaml",
    ] {
        assert_eq!(manifest_plugin_for(name), None, "{name}");
    }

    // No filename is claimed twice across the table.
    let mut seen: Vec<&str> = Vec::new();
    for (_, files) in MANIFEST_PLUGINS {
        for f in *files {
            assert!(!seen.contains(f), "{f} is claimed by two plugins");
            seen.push(f);
            // A claim the lookup could never match is a dead entry.
            assert_eq!(*f, f.to_ascii_lowercase(), "{f} is not lowercase");
        }
    }
}
