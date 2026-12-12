//! A run's place in the agent's history, and a revision a reader writes
//! resolved through the `<name>_git` plane beside the runs.
//!
//! A run is stamped once, at its first call, from the repository the runs
//! plane sits beside: `base` is the commit its working tree sat on, `tree` the
//! git tree that working tree would commit as, and `rev` the commit whose code
//! the run ran — set only when that is known exactly, so a run on uncommitted
//! code has a `base` and no `rev`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use dr_strange_core::compact::{SYNC_COMMIT_PROP, SYNC_ROOT_PROP, history_plane_name};
use dr_strange_core::rev::{RevAnswer, resolve_rev};
use dr_strange_core::{Database, NodeRecord, PropValue};

use crate::error::{Error, Result};
use crate::fold::RunsPlane;
use crate::runs::text;

/// The run props a stamp writes, kept from a run's first call.
pub const STAMP_KEYS: [&str; 4] = ["base", "tree", "tree_partial", "rev"];

/// An untracked file larger than this is left out of a run's tree, which is
/// then marked partial: hashing it would copy it into the repository's objects.
pub const UNTRACKED_LIMIT: u64 = 8 << 20;

/// Where the agent's code stood when a run began.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    /// The commit the working tree sat on.
    pub base: String,
    /// The tree the working tree would commit as; `None` when git was not read.
    pub tree: Option<String>,
    /// Whether an untracked file was too large to be in `tree`.
    pub partial: bool,
    /// The commit whose code the run ran, when that is exact.
    pub rev: Option<String>,
}

impl Stamp {
    /// A stamp naming one commit outright, as an import's `--rev` does.
    pub fn at(rev: &str) -> Self {
        Self {
            base: rev.to_string(),
            tree: None,
            partial: false,
            rev: Some(rev.to_string()),
        }
    }

    /// The run props it writes.
    pub fn entries(&self) -> Vec<(&'static str, String)> {
        let mut out = vec![("base", self.base.clone())];
        out.extend(self.tree.clone().map(|t| ("tree", t)));
        if self.partial {
            out.push(("tree_partial", "true".into()));
        }
        out.extend(self.rev.clone().map(|r| ("rev", r)));
        out
    }

    /// The stamp props an existing run already carries.
    pub fn kept(run: &NodeRecord) -> Vec<(&'static str, String)> {
        STAMP_KEYS
            .iter()
            .map(|k| (*k, text(run, k)))
            .filter(|(_, v)| !v.is_empty())
            .collect()
    }
}

/// Reads a [`Stamp`] when a run begins; cheap to make, so made per call.
#[derive(Debug, Clone, Default)]
pub struct Stamper {
    root: Option<PathBuf>,
    synced: Option<String>,
}

impl Stamper {
    /// Stamps nothing.
    pub const NONE: Self = Self {
        root: None,
        synced: None,
    };

    /// Stamps from the code plane beside `plane`: from git in its tree when
    /// that tree is inside `attached`, the tree this server was given, and
    /// from the plane's synced commit otherwise.
    pub fn of(db: &Database, plane: &RunsPlane, attached: Option<&Path>) -> Self {
        let Some(props) = db
            .plane(plane.code())
            .ok()
            .and_then(|p| p.properties().ok())
        else {
            return Self::NONE;
        };
        let get = |key: &str| match props.get(key).map(|d| &d.value) {
            Some(PropValue::Str(v)) if !v.is_empty() => Some(v.clone()),
            _ => None,
        };
        let root = get(SYNC_ROOT_PROP).map(PathBuf::from).filter(|root| {
            attached.is_some_and(|a| match (root.canonicalize(), a.canonicalize()) {
                (Ok(root), Ok(a)) => root.starts_with(a),
                _ => false,
            })
        });
        Self {
            root,
            synced: get(SYNC_COMMIT_PROP),
        }
    }

    /// Where the code stands now: read from git when the tree can be, else
    /// the plane's synced commit as a `base` alone, since it may be dirty.
    pub fn read(&self) -> Option<Stamp> {
        self.root.as_deref().and_then(worktree).or_else(|| {
            self.synced.clone().map(|base| Stamp {
                base,
                tree: None,
                partial: false,
                rev: None,
            })
        })
    }
}

/// The stamp of the working tree at `root`, read through a scratch index so
/// the user's own staging is never touched.
pub fn worktree(root: &Path) -> Option<Stamp> {
    let base = git(root, None, &["rev-parse", "--verify", "-q", "HEAD"])?;
    let base_tree = git(root, None, &["rev-parse", "HEAD^{tree}"])?;
    let index = ScratchIndex::new(root)?;
    let big: Vec<String> = git(
        root,
        None,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?
    .split('\0')
    .filter(|p| !p.is_empty())
    .filter(|p| std::fs::metadata(root.join(p)).is_ok_and(|m| m.len() > UNTRACKED_LIMIT))
    .map(|p| format!(":(exclude,literal){p}"))
    .collect();
    let mut add = vec!["add", "-A", "--", "."];
    add.extend(big.iter().map(String::as_str));
    git(root, Some(&index.path), &add)?;
    let tree = git(root, Some(&index.path), &["write-tree"])?;
    let partial = !big.is_empty();
    let rev = (!partial && tree == base_tree).then(|| base.clone());
    Some(Stamp {
        base,
        tree: Some(tree),
        partial,
        rev,
    })
}

/// A copy of the repository's index, removed when dropped.
struct ScratchIndex {
    path: PathBuf,
}

impl ScratchIndex {
    fn new(root: &Path) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "drsg-stamp-{}-{}.index",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let own = PathBuf::from(git(
            root,
            None,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?);
        // A repository with nothing staged yet has no index to start from.
        if own.exists() {
            std::fs::copy(&own, &path).ok()?;
            // Git rehashes an entry not older than its index; a newer copy would hide that.
            let modified = std::fs::metadata(&own).and_then(|m| m.modified()).ok()?;
            std::fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|f| f.set_modified(modified))
                .ok()?;
        }
        Some(Self { path })
    }
}

impl Drop for ScratchIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("index.lock"));
    }
}

/// `git` run in `root`, its trimmed output when it succeeds.
pub(crate) fn git(root: &Path, index: Option<&Path>, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let out = cmd.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The commit `written` names, as a full sha or, where the history cannot
/// say, the sha prefix it was written as.
pub fn resolve(db: &Database, plane: &RunsPlane, written: &str) -> Result<String> {
    let history_name = history_plane_name(plane.code());
    let prefix = || is_sha_prefix(written).then(|| written.to_ascii_lowercase());
    let Ok(history) = db.plane(&history_name) else {
        return prefix().ok_or_else(|| {
            Error::Selector(format!(
                "`{written}`: there is no history plane `{history_name}` to resolve it in; \
                 name a commit by its sha, or digest the repository's history"
            ))
        });
    };
    match resolve_rev(&history, None, written)? {
        RevAnswer::One(commit) => Ok(commit.sha.as_str().to_string()),
        RevAnswer::Many(commits) => Err(Error::Selector(format!(
            "`{written}` fits {} commits: {}",
            commits.len(),
            commits
                .iter()
                .map(|c| c.sha.as_str()[..12].to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        RevAnswer::None(why) => prefix()
            .ok_or_else(|| Error::Selector(format!("`{written}` in `{history_name}`: {why}"))),
    }
}

/// Whether `text` can be the start of a commit's sha.
fn is_sha_prefix(text: &str) -> bool {
    (4..=40).contains(&text.len()) && text.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use dr_strange_core::{PropDesc, PropValue};

    use super::*;

    fn sh(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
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
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        sh(dir.path(), &["init", "-q"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        sh(dir.path(), &["add", "a.txt"]);
        sh(dir.path(), &["commit", "-q", "-m", "one"]);
        dir
    }

    fn code_plane(db: &Database, synced: &[(&str, &str)]) {
        let code = db.create_plane("repo", Default::default()).unwrap();
        let mut props = dr_strange_core::Properties::new();
        for (k, v) in synced {
            props.insert((*k).into(), PropDesc::new(PropValue::Str((*v).into())));
        }
        code.set_properties(props).unwrap();
    }

    #[test]
    fn a_clean_tree_is_stamped_with_its_commit() {
        let dir = repo();
        let head = sh(dir.path(), &["rev-parse", "HEAD"]);
        let stamp = worktree(dir.path()).unwrap();
        assert_eq!(stamp.base, head);
        assert_eq!(stamp.rev.as_deref(), Some(head.as_str()));
        assert_eq!(
            stamp.tree.unwrap(),
            sh(dir.path(), &["rev-parse", "HEAD^{tree}"])
        );
    }

    #[test]
    fn a_dirty_tree_has_a_base_and_the_tree_its_commit_will_have() {
        let dir = repo();
        let head = sh(dir.path(), &["rev-parse", "HEAD"]);
        std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "new\n").unwrap();
        let staged_before = sh(dir.path(), &["diff", "--cached", "--name-only"]);
        let stamp = worktree(dir.path()).unwrap();
        assert_eq!(
            (stamp.base.as_str(), stamp.rev.as_deref()),
            (head.as_str(), None)
        );
        assert_eq!(
            sh(dir.path(), &["diff", "--cached", "--name-only"]),
            staged_before,
            "the user's index is untouched"
        );
        sh(dir.path(), &["add", "-A"]);
        sh(dir.path(), &["commit", "-q", "-m", "two"]);
        assert_eq!(
            stamp.tree.unwrap(),
            sh(dir.path(), &["rev-parse", "HEAD^{tree}"])
        );
        assert_eq!(
            worktree(dir.path()).unwrap().rev,
            Some(sh(dir.path(), &["rev-parse", "HEAD"]))
        );
    }

    #[test]
    fn a_large_untracked_file_leaves_the_tree_partial() {
        let dir = repo();
        let big = std::fs::File::create(dir.path().join("big.bin")).unwrap();
        big.set_len(UNTRACKED_LIMIT + 1).unwrap();
        let stamp = worktree(dir.path()).unwrap();
        assert!(stamp.partial && stamp.rev.is_none(), "{stamp:?}");
        assert_eq!(
            stamp.tree.clone().unwrap(),
            sh(dir.path(), &["rev-parse", "HEAD^{tree}"])
        );
        assert!(stamp.entries().contains(&("tree_partial", "true".into())));
    }

    #[test]
    fn a_tree_outside_the_attached_one_is_stamped_from_the_plane() {
        let dir = repo();
        let root = dir.path().to_str().unwrap();
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("repo");
        assert_eq!(Stamper::of(&db, &plane, None).read(), None, "no code plane");
        code_plane(&db, &[(SYNC_ROOT_PROP, root), (SYNC_COMMIT_PROP, "aaaa")]);
        let from_plane = Stamper::of(&db, &plane, None).read().unwrap();
        assert_eq!((from_plane.base.as_str(), from_plane.rev), ("aaaa", None));
        let elsewhere = tempfile::tempdir().unwrap();
        assert_eq!(
            Stamper::of(&db, &plane, Some(elsewhere.path()))
                .read()
                .unwrap()
                .base,
            "aaaa"
        );
        let from_git = Stamper::of(&db, &plane, Some(dir.path())).read().unwrap();
        assert_eq!(from_git.base, sh(dir.path(), &["rev-parse", "HEAD"]));
        assert!(from_git.rev.is_some());
        assert_eq!(Stamper::NONE.read(), None);
    }

    #[test]
    fn an_import_names_its_commit_outright() {
        assert_eq!(
            Stamp::at("abcd").entries(),
            vec![("base", "abcd".to_string()), ("rev", "abcd".to_string())]
        );
    }

    #[test]
    fn without_history_only_a_sha_prefix_resolves() {
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("repo");
        assert_eq!(resolve(&db, &plane, "ABCD12").unwrap(), "abcd12");
        let err = resolve(&db, &plane, "main").unwrap_err().to_string();
        assert!(err.contains("repo_git"), "{err}");
        assert!(!is_sha_prefix("abc") && !is_sha_prefix("main"));
    }
}
