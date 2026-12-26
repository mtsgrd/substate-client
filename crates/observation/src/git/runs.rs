//! Where a test ran, and whether one commit holds another.
use super::context::commit_at;
use super::{default_base, git};
use std::io;
use std::path::Path;
use std::process::Stdio;
use substate_protocol::failures::Run;

/// Whether `commit` is in the history of `of`, or None if this checkout
/// lacks one.
pub fn contains(root: &Path, commit: &str, of: &str) -> Option<bool> {
    let status = git(root)
        .args(["merge-base", "--is-ancestor", commit, of])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    match status.code()? {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

/// A run in this worktree as it is now, or one of `at` as committed.
pub fn run(root: &Path, at: Option<&str>) -> io::Result<Run> {
    let name = at.unwrap_or("HEAD");
    let commit = commit_at(root, name)?
        .ok_or_else(|| io::Error::other(format!("{name} is no commit in this repository")))?;
    let base = default_base(root, &commit)
        .ok_or_else(|| io::Error::other("this commit shares no history with the default branch"))?;
    // A file Git doesn't track yet can be why a test fails.
    let edited = at.is_none() && {
        let status = git(root).args(["status", "--porcelain"]).output()?;
        if !status.status.success() {
            return Err(io::Error::other("git status failed"));
        }
        !status.stdout.is_empty()
    };
    Ok(Run {
        commit,
        base,
        edited,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Checkout, FILE, Repo};

    #[test]
    fn a_run_names_its_commit_and_where_that_left_the_default_branch() {
        let repo = Repo::new();
        let main = run(&repo.linked, None).unwrap();
        let tip = repo.save(FILE, "two\n");
        let topic = run(&repo.linked, None).unwrap();
        assert!(main.on_default() && !topic.on_default() && !topic.edited);
        assert_eq!((&main.commit, &topic.base), (&repo.base, &repo.base));
        assert_eq!(topic.commit, tip);
    }

    #[test]
    fn a_run_in_a_checkout_with_an_untracked_file_is_edited() {
        let repo = Repo::new();
        repo.write("new.txt", "");
        assert!(run(&repo.linked, None).unwrap().edited);
    }

    #[test]
    fn a_run_at_a_named_commit_is_as_if_run_there() {
        let repo = Repo::new();
        let main = run(&repo.linked, None).unwrap();
        repo.save(FILE, "two\n");
        repo.write("new.txt", "");
        assert_eq!(run(&repo.linked, Some("main")).unwrap(), main);
        assert!(run(&repo.linked, Some("nowhere")).is_err());
    }

    #[test]
    fn a_commit_is_held_by_later_ones_and_an_unknown_one_by_none_it_can_tell() {
        let repo = Repo::new();
        repo.save(FILE, "two\n");
        let holds = |commit: &str, of| contains(&repo.linked, commit, of);
        assert_eq!(
            [holds("main", "topic"), holds("topic", "main")],
            [Some(true), Some(false)]
        );
        assert_eq!(holds(&"a".repeat(40), "HEAD"), None);
    }
}
