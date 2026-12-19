//! A local CLI default, separate from the daemon's opaque registration ID.
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use substate_protocol::SessionId;

pub(super) fn default_session() -> io::Result<SessionId> {
    // Fixture actors are named in the scenario, independent of any checkout.
    if crate::fixture_mode()? {
        return Err(io::Error::other(crate::HELP));
    }
    checkout_session(&std::env::current_dir()?)
}

fn checkout_session(dir: &Path) -> io::Result<SessionId> {
    let (root, repository) = crate::git_setup::discover(dir).map_err(io::Error::other)?;
    // Match the observer's repository identity scheme. The canonical root
    // distinguishes linked checkouts. Neither HEAD nor a branch name is stable.
    // Send the path over stdin and never store a Git object (no -w).
    let mut child = Command::new("git")
        .current_dir(&root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let written = write!(stdin, "substate-session-v1\0{}\0", repository.0)
        .and_then(|()| stdin.write_all(root.as_os_str().as_encoded_bytes()));
    drop(stdin);
    let output = child.wait_with_output()?;
    written?;
    let digest = std::str::from_utf8(&output.stdout)
        .unwrap_or_default()
        .trim_end();
    if !output.status.success()
        || !matches!(digest.len(), 40 | 64)
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(io::Error::other("cannot identify checkout"));
    }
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
    let main = checkout_session(&repo.main).unwrap();
    let linked = checkout_session(&repo.linked).unwrap();
    assert_ne!(main, linked);
    let suffix = linked.0.strip_prefix("auto-").unwrap();
    assert!(matches!(suffix.len(), 40 | 64));
    assert!(suffix.bytes().all(|b| b.is_ascii_hexdigit()));

    let alias = repo.main.join("private-alias");
    std::os::unix::fs::symlink(&repo.linked, &alias).unwrap();
    assert_eq!(linked, checkout_session(&alias.join("src")).unwrap());
    git(&repo.linked, &["switch", "--detach", &repo.base]);
    assert_eq!(linked, checkout_session(&repo.linked).unwrap());
    git(&repo.linked, &["switch", "-c", "private-branch"]);
    assert_eq!(linked, checkout_session(&repo.linked).unwrap());
}

#[test]
fn outside_a_checkout_does_not_expose_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let error = checkout_session(dir.path()).unwrap_err().to_string();
    assert!(!error.contains(dir.path().to_str().unwrap()));
}
