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
    use std::fs;

    fn git_in(root: &Path, args: &[&str]) {
        let status = git(root)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    #[test]
    fn a_run_names_its_commit_and_where_that_left_the_default_branch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let commit = |message| git_in(root, &["commit", "-q", "--allow-empty", "-m", message]);
        git_in(root, &["init", "-q", "-b", "main"]);
        commit("one");
        git_in(root, &["switch", "-qc", "topic"]);
        let main = run(root, None).unwrap();
        assert!(main.on_default());
        commit("two");
        let topic = run(root, None).unwrap();
        assert_eq!(topic.base, main.commit);
        assert!(!topic.on_default() && !topic.edited);

        fs::write(root.join("new.txt"), "").unwrap();
        assert!(run(root, None).unwrap().edited);
        assert_eq!(run(root, Some("main")).unwrap(), main);
        assert!(run(root, Some("nowhere")).is_err());

        assert_eq!(contains(root, &main.commit, &topic.commit), Some(true));
        assert_eq!(contains(root, &topic.commit, &main.commit), Some(false));
        assert_eq!(contains(root, &"a".repeat(40), "HEAD"), None);
    }
}
