//! A local CLI default, separate from the daemon's opaque registration ID.
use std::io;
use std::path::Path;
use substate_protocol::SessionId;

pub(super) fn default_session() -> io::Result<SessionId> {
    // Fixture actors are named in the scenario, independent of any checkout.
    if crate::fixture_mode()? {
        return Err(io::Error::other(crate::HELP));
    }
    let run = substate_client::remote::cloud_run(&crate::Home::base_path()?);
    checkout_session(&std::env::current_dir()?, run.as_deref())
}

/// Every cloud container has the repository at the same path, so its run
/// tells its session from the others'.
fn checkout_session(dir: &Path, run: Option<&str>) -> io::Result<SessionId> {
    let (root, repository) = crate::git_setup::discover(dir).map_err(io::Error::other)?;
    // Match the observer's repository identity scheme. The canonical root
    // distinguishes linked checkouts. Neither HEAD nor a branch name is stable.
    let mut input = format!("substate-session-v1\0{}\0", repository.0).into_bytes();
    input.extend_from_slice(root.as_os_str().as_encoded_bytes());
    if let Some(run) = run {
        input.push(0);
        input.extend_from_slice(run.as_bytes());
    }
    let digest = substate_observation::hash_object(&root, &input)?
        .ok_or_else(|| io::Error::other("cannot identify checkout"))?;
    Ok(SessionId(format!("auto-{digest}")))
}

#[cfg(test)]
mod worktrees {
    include!("../../../tests/fixtures/worktrees.rs");
}

#[test]
fn checkout_id_survives_aliases_and_branch_changes_but_separates_linked_trees() {
    use worktrees::{Repo, git};
    let repo = Repo::new();
    let main = checkout_session(&repo.main, None).unwrap();
    let linked = checkout_session(&repo.linked, None).unwrap();
    assert_ne!(main, linked);
    let runs = ["one", "two"].map(|run| checkout_session(&repo.main, Some(run)).unwrap());
    assert_ne!(runs[0], runs[1]);
    assert!(!runs.contains(&main));
    let suffix = linked.0.strip_prefix("auto-").unwrap();
    assert!(substate_protocol::is_object_id(suffix));

    let alias = repo.main.join("private-alias");
    std::os::unix::fs::symlink(&repo.linked, &alias).unwrap();
    assert_eq!(linked, checkout_session(&alias.join("src"), None).unwrap());
    git(&repo.linked, &["switch", "--detach", &repo.base]);
    assert_eq!(linked, checkout_session(&repo.linked, None).unwrap());
    git(&repo.linked, &["switch", "-c", "private-branch"]);
    assert_eq!(linked, checkout_session(&repo.linked, None).unwrap());
}

#[test]
fn outside_a_checkout_does_not_expose_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let error = checkout_session(dir.path(), None).unwrap_err().to_string();
    assert!(!error.contains(dir.path().to_str().unwrap()));
}
