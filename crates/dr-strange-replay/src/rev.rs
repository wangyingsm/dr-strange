//! A run's place in the agent's history: the commit of the repository the
//! runs plane sits beside, stored on the run as `rev`, and a revision a
//! reader writes resolved through that repository's `<name>_git` plane.

use dr_strange_core::Database;
use dr_strange_core::compact::{SYNC_COMMIT_PROP, history_plane_name};
use dr_strange_core::rev::{RevAnswer, resolve_rev};

use crate::error::{Error, Result};
use crate::fold::RunsPlane;

/// The commit the code plane beside `plane` was last synced to: the agent's
/// revision while it runs, when the agent is that repository.
pub fn agent_rev(db: &Database, plane: &RunsPlane) -> Option<String> {
    let props = db.plane(plane.code()).ok()?.properties().ok()?;
    match &props.get(SYNC_COMMIT_PROP)?.value {
        dr_strange_core::PropValue::Str(sha) if !sha.is_empty() => Some(sha.clone()),
        _ => None,
    }
}

/// The commit `written` names, as a full sha or, where the history cannot
/// say, the sha prefix it was written as.
pub fn resolve(db: &Database, plane: &RunsPlane, written: &str) -> Result<String> {
    let history_name = history_plane_name(plane.code());
    let prefix = || is_sha_prefix(written).then(|| written.to_ascii_lowercase());
    let Ok(history) = db.plane(&history_name) else {
        return prefix().ok_or_else(|| {
            Error::Selector(format!(
                "`rev={written}`: there is no history plane `{history_name}` to resolve it in; \
                 name a commit by its sha, or digest the repository's history"
            ))
        });
    };
    match resolve_rev(&history, None, written)? {
        RevAnswer::One(commit) => Ok(commit.sha.as_str().to_string()),
        RevAnswer::Many(commits) => Err(Error::Selector(format!(
            "`rev={written}` fits {} commits: {}",
            commits.len(),
            commits
                .iter()
                .map(|c| c.sha.as_str()[..12].to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        RevAnswer::None(why) => prefix()
            .ok_or_else(|| Error::Selector(format!("`rev={written}` in `{history_name}`: {why}"))),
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

    #[test]
    fn the_agent_rev_is_the_code_plane_s_synced_commit() {
        let db = Database::in_memory().unwrap();
        let plane = RunsPlane::of("repo");
        assert_eq!(agent_rev(&db, &plane), None, "no code plane");
        let code = db.create_plane("repo", Default::default()).unwrap();
        assert_eq!(agent_rev(&db, &plane), None, "a plane never synced");
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut props = dr_strange_core::Properties::new();
        props.insert(
            SYNC_COMMIT_PROP.into(),
            PropDesc::new(PropValue::Str(sha.into())),
        );
        code.set_properties(props).unwrap();
        assert_eq!(agent_rev(&db, &plane).as_deref(), Some(sha));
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
